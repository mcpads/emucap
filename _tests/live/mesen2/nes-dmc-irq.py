"""Verify a real DMC get, delivered byte, terminal IRQ and CPU service in a generated NROM."""

import argparse
import importlib
import json
import os
from pathlib import Path
import struct
import subprocess
from support import default_binary

base = importlib.import_module("nes-irq")
ROW = struct.Struct("<QQQQHHH8BHHB")
DMC = 4


def cartridge(path):
    base.cartridge(path)
    rom = bytearray(path.read_bytes())

    def code(pc, b):
        start = 16 + pc - 0xC000
        rom[start : start + len(b)] = b

    # Mask frame IRQ, then transfer 65 bytes starting at $FFC0 while IRQ is masked.
    # A real $4015 read sees DMC bit 7, CLI accepts the pending IRQ, $4010 clears.
    # Repeat with a one-byte sample and clear via $4015. Finally enable looping
    # with IRQ enabled so each consumed byte reloads the sample without an IRQ.
    code(
        0xC200,
        bytes.fromhex(
            """
      78 a940 8d1740 a900 8d1540
      a98f 8d1040 a9ff 8d1240 a904 8d1340 a910 8d1540
      2c1540 10fb 58 ea ea 78
      a98f 8d1040 a920 8d1240 a900 8d1340 a910 8d1540
      2c1540 10fb a900 8d1540
      a9cf 8d1040 a910 8d1540 2c0220 10fb 2c0220 10fb
      a900 8d1540 8d1040 4c00c2
    """
        ),
    )
    code(0xC300, bytes.fromhex("48 a90f 8d1040 68 40"))
    code(0xC800, b"\xa7")
    code(0xFFC0, bytes((i * 37 + 19) & 255 for i in range(58)))
    path.write_bytes(rom)


def validate(rows, rom):
    before_fetch = None
    terminal = None
    stats = dict(
        fetches=0,
        rom_differences=0,
        deliveries=0,
        discarded=0,
        wraps=0,
        terminals=0,
        loops=0,
        active_4010_clear=0,
        active_4015_clear=0,
        masked_irq_samples=0,
        hardware=0,
    )
    samples = []
    for r in rows:
        phase, value, irq, prev = r[7], r[8], r[11], r[14]
        remaining, next_addr, flags = r[15:]
        if phase == 15:
            assert (
                before_fetch is None
                and r[6] >= 0x8000
                and prev == remaining == next_addr == flags == 0
            )
            image_byte = rom[16 + (r[6] & 0x3FFF)]
            if value != image_byte:
                # During BIT $4015 the DMA path can resolve through an internal
                # register mirror. Verify the bus result again at buffer handoff.
                assert (r[6], r[5], value, image_byte) == (0xFFF7, 0xC21F, 0, 6)
                stats["rom_differences"] += 1
            before_fetch = r
            stats["fetches"] += 1
        elif phase in (16, 20):
            assert before_fetch and (before_fetch[6], before_fetch[8]) == (r[6], value)
            assert r[1] == before_fetch[1] and r[2] >= before_fetch[2]
            before_fetch = None
            if phase == 16:
                stats["deliveries"] += 1
                assert (
                    next_addr == (0x8000 if r[6] == 65535 else r[6] + 1) and flags <= 3
                )
                if r[6] == 65535:
                    stats["wraps"] += 1
                terminal = r if remaining == 0 else None
            else:
                stats["discarded"] += 1
        elif phase == 17:
            assert (
                terminal
                and terminal[6:9:2] == r[6:9:2]
                and flags == 1
                and irq == prev | DMC
            )
            stats["terminals"] += 1
            terminal = None
        elif phase in (18, 19):
            assert irq == prev & ~DMC and r[6] == (0x4010 if phase == 18 else 0x4015)
            if phase == 18:
                assert value & 128 == 0
            stats["active_4010_clear" if phase == 18 else "active_4015_clear"] += bool(
                prev & DMC
            )
        elif phase == 21:
            assert (
                terminal
                and terminal[6:9:2] == r[6:9:2]
                and flags & 2
                and remaining == 1
                and next_addr == 0xC800
            )
            terminal = None
            stats["loops"] += 1
        elif phase == 0:
            stats["masked_irq_samples"] += bool(
                irq & DMC and r[10] & 4 and not r[13] & 4
            )
            samples.append((r[1], irq & r[12] if not r[10] & 4 else 0))
        elif phase == 1:
            assert (
                next(effective for tick, effective in reversed(samples) if tick < r[1])
                == DMC
            )
            stats["hardware"] += 1
    assert all(
        stats[k] > 0
        for k in (
            "loops",
            "terminals",
            "wraps",
            "active_4010_clear",
            "active_4015_clear",
            "hardware",
            "masked_irq_samples",
        )
    )
    assert stats["rom_differences"] == 1
    assert stats["fetches"] == stats["deliveries"] + stats["discarded"]
    return stats


def run_native(binary, out, script, rom):
    with (out / (script.stem + ".log")).open("w") as log:
        subprocess.run(
            [
                binary,
                "--testRunner",
                "--timeout=30",
                "--donotSaveSettings",
                "--debug.scriptWindow.allowIoOsAccess=true",
                script,
                rom,
            ],
            env=dict(
                os.environ,
                HOME=str(out),
                XDG_CONFIG_HOME=str(out),
                EMUCAP_NES_IRQ_OUT=str(out),
            ),
            stdout=log,
            stderr=subprocess.STDOUT,
            check=True,
            timeout=60,
        )


def oam_negative(binary, out):
    # OAM DMA copies $0200..$02FF. The guest reads the copied sprite byte
    # back via $2004 to prove that DMA actually ran while DMC was disabled.
    rom = out / "oam.nes"
    base.cartridge(rom)
    raw = bytearray(rom.read_bytes())
    setup = bytes.fromhex("78 a940 8d1740 a900 8d1540 4c00c2")
    raw[16 : 16 + len(setup)] = setup
    body = bytes.fromhex(
        "a95a 8d2902 a900 8d0320 a902 8d1440 a929 8d0320 ad0420 8515 4c00c2"
    )
    raw[0x210 : 0x210 + len(body)] = body
    rom.write_bytes(raw)
    run_native(binary, out, Path(__file__).with_name("nes-dmc-oam.lua"), rom)
    ticks, rows = map(int, (out / "oam-result").read_text().split())
    return {"cpu_ticks": ticks, "cpu_and_dmc_rows": rows, "dmc_rows": 0}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=default_binary())
    args = p.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True)
    rom = out / "dmc.nes"
    cartridge(rom)
    run_native(args.binary, out, Path(__file__).with_suffix(".lua"), rom)
    copies = []
    epochs = []
    for i in (0, 1):
        rows = list(ROW.iter_unpack((out / f"rows-{i}").read_bytes()))
        a, b = [
            list(map(int, (out / f"{s}-{i}").read_text().split()))
            for s in ("open", "close")
        ]
        assert b[0] - a[0] == len(rows) and b[3] == a[3]
        assert all(
            r[0] == a[0] + j
            and a[1] <= r[1] <= b[1]
            and a[2] <= r[3] <= b[2]
            and a[4] <= r[2] <= b[4]
            for j, r in enumerate(rows)
        )
        assert all(all(x[k] <= y[k] for k in (1, 2, 3)) for x, y in zip(rows, rows[1:]))
        stats = validate(rows, rom.read_bytes())
        epochs.append(a[3])
        copies.append([(r[0] - a[0], r[1], r[2], r[3] - a[2], *r[4:]) for r in rows])
    assert copies[0] == copies[1] and epochs[1] > epochs[0]
    n, size = map(int, (out / "limit-close").read_text().split())
    assert n - int((out / "limit-open").read_text()) > 1 and size == ROW.size
    print(
        json.dumps(
            dict(
                rows=len(rows),
                epochs=epochs,
                oam_only=oam_negative(args.binary, out),
                **stats,
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
