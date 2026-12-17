"""Check the SM83 pipeline's first serviced opcode after a native safe-halt restore."""

import argparse
import importlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from support import ROOT, default_binary

guest = importlib.import_module("gb-irq-interval")


def check(result, double_speed, color):
    rows = [s.split("\t") for s in result.read_text().splitlines()]
    assert [r[0] for r in rows] == [
        "before",
        "saved",
        "parked",
        "loaded",
        "dispatch",
        "opcode",
        "successor",
    ], rows
    before, saved, parked, loaded, dispatch, opcode, successor = rows
    assert before[1:] == saved[1:]
    assert tuple(map(int, saved[1:4])) == (0x150, 0xF3, 0x150)
    assert len(saved) == 24
    # Native frame, KEY1, and all 14 public SM83 register/control fields.
    assert saved[8:] == loaded[8:] == dispatch[8:]
    if color:
        assert bool(int(saved[9]) & 0x80) == double_speed
    assert saved[3:5] == loaded[3:5] == dispatch[3:5]
    assert int(loaded[6]) == int(parked[6]) + 1 == int(saved[6]) + 1
    assert loaded[5] == parked[5] == dispatch[5] and loaded[7] == dispatch[7]
    assert int(successor[5]) == int(loaded[5]) + 1
    assert int(successor[7]) == int(loaded[7]) + 1
    assert tuple(map(int, opcode[1:])) == (0x150, 0xF3, int(saved[4]))
    assert tuple(map(int, successor[1:5])) == (0x151, 0x31, 0x151, int(saved[4]) + 4)
    print(
        f"saved PC=0x0150 tick={saved[4]} native_count={loaded[5]} "
        f"callback={int(dispatch[1]):#06x}/{int(dispatch[2]):#04x} fetch=0x0150/0xf3"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--header", required=True, type=Path)
    parser.add_argument("--binary", type=Path, default=default_binary())
    args = parser.parse_args()
    native = args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix="emucap-sm83-restore-") as tmp:
        work = Path(tmp)
        app = next((p for p in native.parents if p.suffix == ".app"), None)
        if app:
            copy = work / "Mesen.app"
            shutil.copytree(app, copy, symlinks=True)
            native = copy / native.relative_to(app)
            shutil.copyfile(
                ROOT / "adapters/mesen2/portable-settings.json",
                native.parent / "settings.json",
            )
        for system, double_speed in (("gb", False), ("gbc", False), ("gbc", True)):
            rom = work / f"irq.{system}"
            guest.cartridge(args.header, rom, double_speed=double_speed)
            result = work / f"{system}-{int(double_speed)}.tsv"
            subprocess.run(
                [
                    native,
                    "--testRunner",
                    "--timeout=30",
                    "--donotSaveSettings",
                    "--debug.scriptWindow.allowIoOsAccess=true",
                    Path(__file__).with_suffix(".lua"),
                    rom,
                ],
                env=dict(os.environ, EMUCAP_GB_SAVE_RESULT=str(result)),
                timeout=50,
                check=True,
            )
            print(system, "double" if double_speed else "normal", end=" ")
            check(result, double_speed, system == "gbc")


if __name__ == "__main__":
    main()
