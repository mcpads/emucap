"""Check real RP2A03 IRQ/NMI selection, stack transfers, BRK and RTI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
from support import default_binary

ROW = struct.Struct("<QQQQHHH8B")


def cartridge(path, both=False):
    prg = bytearray([0xEA] * 0x4000)

    def code(pc, asm):
        b = bytes.fromhex(asm)
        prg[pc - 0xC000 : pc - 0xC000 + len(b)] = b

    code(0xC000, "78 d8 a2ff 9a a900 8500 8d0020 8d0120 4c00c2")
    # SEI throughout warmup. The four-step APU frame IRQ remains pending.
    # A first NMI disables PPUCTRL's NMI output inside VBlank. CLI followed
    # by STA $2000 reasserts NMI while the frame IRQ is still enabled.
    code(
        0xC200,
        """
        78 a900 8500 8d0020 8d1740
        2c0220 10fb 2c0220 10fb
        a980 8d0020
        a500 f0fc
        a980 58 8d0020 ea ea 78
        00 ea 4c00c2
    """,
    )
    code(0xC300, "48 ad1540 68 40")  # IRQ/BRK acknowledges the frame-counter IRQ
    code(0xC400, "48 a900 8d0020 e600 68 40")  # NMI disables its output; preserve A
    if both:
        # Write-only PPUCTRL reads the PPU I/O latch. Seed bit 7 via PPUMASK.
        # The RMW dummy write asserts NMI one cycle before the final write.
        p = prg.find(bytes.fromhex("a980 58 8d0020 ea ea 78"))
        assert p > 0
        prg[p : p + 14] = bytes.fromhex("a980 8d0120 58 ee0020 ea 78 00 ea ea")
        prg[p + 14 : p + 17] = bytes.fromhex("4c00c2")
    prg[-6:] = struct.pack("<HHH", 0xC400, 0xC000, 0xC300)
    path.write_bytes(b"NES\x1a" + bytes([1, 1]) + bytes(10) + prg + bytes(0x2000))


def validate(rows):
    assert rows and all(
        b[0] == a[0] + 1 and b[1] >= a[1] and b[2] >= a[2] and b[3] >= a[3]
        for a, b in zip(rows, rows[1:])
    )
    assert all(r[14] == 0 and r[13] < 64 for r in rows)
    sampled = [r for r in rows if r[7] == 0]
    assert any(r[11] & r[12] and r[10] & 4 and not r[13] & 4 for r in sampled)
    events = [r for r in rows if r[7]]
    cases = []
    rti_spans = []
    for i, r in enumerate(events):
        if r[7] in (1, 2):
            a = events[i : i + 8]
            assert [v[7] for v in a] == [r[7], 3, 4, 5, 6, 7, 8, 9]
            _, hi, lo, sel, status, vlo, vhi, end = a[:8]
            pc = (r[4] + (r[7] == 2)) & 65535
            assert (hi[8] << 8 | lo[8]) == pc
            assert [x[6] for x in (hi, lo, status)] == [
                256 + ((r[9] - n) & 255) for n in range(3)
            ]
            assert (status[8] & 0x30) == (0x30 if r[7] == 2 else 0x20)
            vector = 0xFFFA if sel[13] & 1 else 0xFFFE
            assert sel[6] == vlo[6] == end[6] == vector and vhi[6] == vector + 1
            assert (
                end[4]
                == (vlo[8] | vhi[8] << 8)
                == {0xFFFA: 0xC400, 0xFFFE: 0xC300}[vector]
            )
            cases.append(
                dict(
                    kind=r[7],
                    latches=r[13],
                    irq_sources=r[11],
                    vector=vector,
                    cycles=end[1] - r[1],
                    master_ticks=end[2] - r[2],
                )
            )
        if r[7] == 10:
            a = events[i : i + 5]
            assert [v[7] for v in a] == [10, 11, 12, 13, 14]
            _, ps, lo, hi, end = a
            rti_spans.append((end[1] - r[1], end[2] - r[2]))
            assert [v[6] for v in (ps, lo, hi)] == [
                256 + ((r[9] + n) & 255) for n in (1, 2, 3)
            ]
            assert end[10] == ps[8] & 0xCF and end[4] == (lo[8] | hi[8] << 8)
    assert {(x["kind"], x["vector"]) for x in cases} >= {
        (1, 0xFFFA),
        (1, 0xFFFE),
        (2, 0xFFFE),
    }, cases
    assert all(
        (x["cycles"], x["master_ticks"]) == ((7, 84) if x["kind"] == 1 else (5, 60))
        for x in cases
    )
    assert rti_spans and all(pair == (4, 48) for pair in rti_spans)
    return cases


def run(a):
    out = a.output.resolve()
    out.mkdir(parents=True)
    rom = out / "irq.nes"
    cartridge(rom, a.both)
    with (out / "log").open("w") as f:
        subprocess.run(
            [
                a.binary,
                "--testRunner",
                "--timeout=30",
                "--donotSaveSettings",
                "--debug.scriptWindow.allowIoOsAccess=true",
                Path(__file__).with_suffix(".lua"),
                rom,
            ],
            env=dict(
                os.environ,
                HOME=str(out),
                XDG_CONFIG_HOME=str(out),
                EMUCAP_NES_IRQ_OUT=str(out),
            ),
            stdout=f,
            stderr=subprocess.STDOUT,
            timeout=60,
            check=True,
        )
    norms = []
    epochs = []
    for i in (0, 1):
        rows = list(ROW.iter_unpack((out / f"rows-{i}").read_bytes()))
        cases = validate(rows)
        start, close = [
            list(map(int, (out / f"{phase}-{i}").read_text().split()))
            for phase in ("open", "close")
        ]
        assert close[0] - start[0] == len(rows) and start[3] == close[3]
        assert all(
            start[1] <= r[1] <= close[1]
            and start[2] <= r[3] <= close[2]
            and start[4] <= r[2] <= close[4]
            for r in rows
        )
        norms.append(
            [(r[0] - start[0], r[1], r[2], r[3] - start[2], *r[4:]) for r in rows]
        )
        epochs.append(start[3])
    assert norms[0] == norms[1] and epochs[1] > epochs[0]
    count, length = map(int, (out / "limit-close").read_text().split())
    assert count - int((out / "limit-open").read_text()) > 1 and length == ROW.size
    assert any(
        x["kind"] == 1
        and x["vector"] == 0xFFFA
        and x["latches"] & 8
        and bool(x["latches"] & 2) == a.both
        for x in cases
    ), cases
    return dict(
        rows=len(rows),
        epochs=epochs,
        cases=cases,
        rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--both", action="store_true")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=default_binary())
    print(json.dumps(run(p.parse_args()), indent=2))
