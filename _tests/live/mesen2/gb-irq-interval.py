"""Native DMG/CGB IRQ service, RETI, actual wake and suppressed opcode-increment witness."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

from support import default_binary

ROW = struct.Struct("<QQQHHHHBBBBBB")


def cartridge(header, path, *, double_speed=False):
    rom = bytearray(0x8000)
    logo = header.read_bytes()[0x104:0x134]
    assert len(logo) == 48 and any(logo)
    rom[0x104:0x134] = logo
    rom[0x134:0x13E] = b"EMUCAP IRQ"
    rom[0x143] = 0x80 if path.suffix == ".gbc" else 0

    def code(address, instructions):
        data = bytes.fromhex(instructions)
        rom[address : address + len(data)] = data

    code(0x100, "00 c35001")
    if double_speed:
        assert path.suffix == ".gbc"
        code(0x100, "00 c30003")
        code(0x300, "f3 3e01 e04d 1000 c35001")  # KEY1 + STOP before the observed loop
    code(0x000, "c35001")  # canceled vector recovers with a fresh SP
    for vector in (0x40, 0x48, 0x50, 0x58, 0x60):
        code(vector, "d9")  # real RETI at each vector
    code(
        0x150,
        """
        f3 31f0df af e00f 3e01 eaffff
        76
        af e00f fb 00 76
        f3 3e01 e00f 76 04
        3e1f eaffff e00f fb 00 00
        c30002
    """,
    )
    # Entry at $02xx. High return byte $02 pushed to IE at $ffff cancels VBlank.
    code(0x200, "f3 310000 3e01 eaffff e00f fb 00 00 c35001")
    rom[0x14D] = (-sum(rom[0x134:0x14D]) - 25) & 255
    rom[0x14E:0x150] = (sum(rom) & 65535).to_bytes(2, "big")
    path.write_bytes(rom)


def check(rows):
    assert rows and all(
        b[0] == a[0] + 1 and b[1] >= a[1] and b[2] >= a[2]
        for a, b in zip(rows, rows[1:])
    )
    phases = [r[7] for r in rows]
    assert set(phases) == set(range(13)), phases
    assert {bool(r[11] & 1) for r in rows if r[7] == 1} == {True, False}
    vectors = []
    for i, r in enumerate(rows):
        if r[7] == 2:
            assert phases[i : i + 5] == [2, 3, 4, 5, 6]
            _, high, select, low, entered = rows[i : i + 5]
            assert all(x[2:4] == r[2:4] for x in (high, select, low, entered))
            assert high[5] == (r[5] - 1) & 65535 and low[5] == (r[5] - 2) & 65535
            assert (high[6] << 8 | low[6]) == r[3]
            mask = select[8] & select[9] & 31
            assert select[6] == (mask & -mask) == entered[6]
            assert (
                entered[4]
                == {0: 0, 1: 0x40, 2: 0x48, 4: 0x50, 8: 0x58, 16: 0x60}[entered[6]]
                and not entered[11] & 1
            )
            vectors.append(entered[4])
        if r[7] == 9:
            assert phases[i : i + 4] == [9, 10, 11, 12]
            _, low, high, end = rows[i : i + 4]
            assert end[11] & 1 and (high[6] << 8 | low[6]) == end[4] == end[6]
            assert end[5] == (r[5] + 2) & 65535
        if r[7] == 8:
            assert r[4] == r[3] and r[6] == 0x04
    assert vectors == [0x40, 0x40, 0x48, 0x50, 0x58, 0x60, 0], vectors
    return phases


def run(args, system, *, double_speed=False):
    out = args.output / ("gbc-double" if double_speed else system)
    out.mkdir(parents=True)
    rom = out / ("irq." + system)
    cartridge(args.header, rom, double_speed=double_speed)
    with (out / "log").open("w") as log:
        subprocess.run(
            [
                args.binary,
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
                EMUCAP_GB_IRQ_OUT=str(out),
            ),
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=55,
            check=True,
        )
    normalized = []
    epochs = []
    for n in (0, 1):
        raw = (out / f"rows-{n}").read_bytes()
        rows = list(ROW.iter_unpack(raw))
        phases = check(rows)
        assert all(bool(r[11] & 16) == double_speed for r in rows)
        service_ticks = [rows[i + 4][1] - r[1] for i, r in enumerate(rows) if r[7] == 2]
        reti_ticks = [rows[i + 3][1] - r[1] for i, r in enumerate(rows) if r[7] == 9]
        assert service_ticks == [20] * 7 and reti_ticks == [12] * 6
        start, end = [
            list(map(int, (out / f"{f}-{n}").read_text().split()))
            for f in ("open", "close")
        ]
        assert end[0] - start[0] == len(rows) and start[3] == end[3]
        assert all(
            start[1] <= r[1] <= end[1] and start[2] <= r[2] <= end[2] for r in rows
        )
        normalized.append(
            [tuple([r[0] - start[0], r[1], r[2] - start[2], *r[3:]]) for r in rows]
        )
        epochs.append(start[3])
    assert normalized[0] == normalized[1] and epochs[1] > epochs[0], (
        epochs,
        normalized,
    )
    count, length = map(int, (out / "limit-close").read_text().split())
    assert length == ROW.size and count - int((out / "limit-open").read_text()) > 1
    return dict(
        phases=phases,
        epochs=epochs,
        service_ticks=service_ticks,
        reti_ticks=reti_ticks,
        sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("header", "output"):
        parser.add_argument("--" + field, type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=default_binary())
    args = parser.parse_args()
    results = {s: run(args, s) for s in ("gb", "gbc")}
    results["gbc-double"] = run(args, "gbc", double_speed=True)
    print(json.dumps(results, indent=2))
