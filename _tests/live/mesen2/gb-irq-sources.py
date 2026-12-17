"""Independently check SM83 device requests, IF changes and accepted service in one CPU epoch."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess

from support import default_binary

base = importlib.import_module("gb-irq-interval")
ROW = base.ROW


def cartridge(header, rom):
    base.cartridge(header, rom)
    data = bytearray(rom.read_bytes())
    # Clear IF and IE. Enable CGB/DMG timer reload, internal serial clock,
    # STAT VBlank edge and change the input matrix selector with neutral buttons.
    program = bytes.fromhex(
        """
        f3 31f0df af eaffff 3ee0 e00f
        3efc e006 3eff e005 3e05 e007
        3e81 e002 3e10 e041 3e10 e000 3e20 e000
        010018 0b 78 b1 20fb
        af e007 e041 3e1f eaffff fb 00 00 00 00 f3 c35001
    """
    )
    data[0x150 : 0x150 + len(program)] = program
    data[0x14E:0x150] = bytes(2)
    data[0x14E:0x150] = (sum(data) & 65535).to_bytes(2, "big")
    rom.write_bytes(data)


def validate(rows, opening, closing):
    flags = opening
    repeated, overlap, sources = 0, 0, set()
    for r in rows:
        phase = r[7]
        before, arg = divmod(r[6], 256)
        if phase >= 13:
            assert r[3] == r[4] and before == flags
            if phase == 13:
                assert arg in (1, 2, 4, 8, 16)
                sources.add(arg)
                repeated += bool(flags & arg)
                overlap += bool(flags & ~arg)
                flags |= arg
            elif phase == 14:
                flags = arg & 31
            else:
                assert phase == 15 and arg in (1, 2, 4, 8, 16)
                flags &= ~arg
        assert r[8] == flags, (r, flags)
    assert flags == closing and sources == {1, 2, 4, 8, 16} and repeated and overlap
    return dict(
        repeated=repeated,
        overlap=overlap,
        requests={
            k: sum(r[7] == 13 and r[6] & 255 == k for r in rows)
            for k in sorted(sources)
        },
    )


def run(args, system):
    out = args.output / system
    out.mkdir(parents=True)
    rom = out / ("sources." + system)
    cartridge(args.header, rom)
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
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=55,
            check=True,
            env=dict(
                os.environ,
                HOME=str(out),
                XDG_CONFIG_HOME=str(out),
                EMUCAP_GB_IRQ_OUT=str(out),
            ),
        )
    norm = []
    for i in (0, 1):
        a, b = [
            list(map(int, (out / f"{k}-{i}").read_text().split()))
            for k in ("open", "close")
        ]
        rows = list(ROW.iter_unpack((out / f"rows-{i}").read_bytes()))
        check = validate(rows, a[4], b[4])
        assert len(rows) == b[0] - a[0] and a[3] == b[3] and (i == 0 or a[3] > epoch)
        epoch = a[3]
        assert all(
            r[0] == a[0] + j and a[1] <= r[1] <= b[1] and a[2] <= r[2] <= b[2]
            for j, r in enumerate(rows)
        )
        assert [r[1:] for r in rows if r[7] < 13] == [
            r[1:] for r in ROW.iter_unpack((out / f"cpu-{i}").read_bytes())
        ]
        assert [r[6] for r in rows if r[7] == 6] == [1, 2, 4, 8, 16]
        norm.append([(r[0] - a[0], r[1], r[2] - a[2], *r[3:]) for r in rows])
    assert norm[0] == norm[1]
    n, length = map(int, (out / "limit-close").read_text().split())
    assert n - int((out / "limit-open").read_text()) > 1 and length == 38
    return dict(
        rows=len(rows),
        source_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
        **check,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("header", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--binary", type=Path, default=default_binary())
    a = p.parse_args()
    print(json.dumps({s: run(a, s) for s in ("gb", "gbc")}, indent=2))
