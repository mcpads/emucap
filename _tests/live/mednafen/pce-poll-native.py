"""Check direct per-read PCE input against six guest RAM bytes and a multitap control."""

import argparse
import os
from pathlib import Path
import subprocess
from native_probe import link_probe

HERE = Path(__file__).resolve().parent


def cartridge(path, unowned=False):
    rom = bytearray(32768)
    # Page zero maps I/O and page one maps work RAM.
    code = bytearray.fromhex("a9ff 5301 a9f8 5302")
    for i, n in enumerate([0, 0, 1, 1, 2, 3]):
        code.extend((0xA9, n, 0x8D, 0, 0x10, 0xAD, i, 0x10, 0x8D, i, 0x20))
    # HuC6280 block moves return zero for this I/O region and never service the pad.
    code.extend(bytes.fromhex("73 0010 0620 0100"))
    code.extend(bytes.fromhex("4c0010" if unowned else "4c00e1"))
    rom[: len(code)] = code
    check = bytearray()
    for i in range(7):
        check.extend((0xAD, i, 0x20, 0xEA))
    check.extend((0x4C, 0x20, 0xE1))
    rom[0x100 : 0x100 + len(check)] = check
    # The managed test waits for the next video frame after producing the six responses.
    rom[0x120:0x123] = bytes.fromhex("4c20e1")
    rom[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(rom)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("source", type=Path)
    p.add_argument("output", type=Path)
    a = p.parse_args()
    out = a.output.resolve()
    out.mkdir(exist_ok=True)
    link_probe(a.source, out / "pce-probe", HERE / "pce-poll-probe.cpp")
    rom = out / "probe.pce"
    cartridge(rom)
    for tap, mode in ((0, 2), (1, 2), (0, 6)):
        home = out / f"home-{tap}-{mode}"
        home.mkdir(exist_ok=True)
        env = dict(
            os.environ,
            MEDNAFEN_HOME=str(home),
            SDL_VIDEODRIVER="dummy",
            SDL_AUDIODRIVER="dummy",
        )
        proc = subprocess.run(
            [
                out / "pce-probe",
                "-force_module",
                "pce",
                "-sound",
                "0",
                "-vdriver",
                "softfb",
                "-pce.input.multitap",
                str(tap),
                "-pce.input.port1",
                "gamepad",
                "-pce.input.port1.gamepad.mode_select.defpos",
                str(mode),
                rom,
            ],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=30,
        )
        (out / f"tap-{tap}-mode-{mode}.log").write_bytes(proc.stdout)
        proc.check_returncode()
        lines = proc.stdout.decode(errors="replace").splitlines()
        rows = [list(map(int, s.split()[1:])) for s in lines if s.startswith("PORT ")]
        ram = [int(s.split()[1]) for s in lines if s.startswith("RAM ")]
        if tap or mode == 6:
            assert not rows and "FENCE 0 0" in lines, lines[-10:]
        else:
            assert len(rows) == 6 and "FENCE 6 1" in lines
            assert [r[3] for r in rows] == list(range(0x1000, 0x1006))
            assert [r[4] for r in rows] == list(range(0x1FF000, 0x1FF006))
            assert all(a[1] < b[1] and a[2] < b[2] for a, b in zip(rows, rows[1:]))
            assert (
                [r[-1] for r in rows] == ram[:6] == [0xBE, 0xBD, 0xBE, 0xBD, 0xBB, 0xBB]
            ), (rows, ram)
        assert ram[-1] == 0
        if mode == 6:
            assert ram == [0xBF, 0xBF, 0xB0, 0xB0, 0xBF, 0xBF, 0], ram
        print("tap", tap, "mode", mode, "reads", len(rows), "RAM", bytes(ram).hex())

    cartridge(rom, unowned=True)
    home = out / "home-unowned"
    home.mkdir(exist_ok=True)
    proc = subprocess.run(
        [
            out / "pce-probe",
            "-force_module",
            "pce",
            "-sound",
            "0",
            "-vdriver",
            "softfb",
            "-pce.input.multitap",
            "0",
            "-pce.input.port1",
            "gamepad",
            rom,
        ],
        env=dict(
            os.environ,
            MEDNAFEN_HOME=str(home),
            SDL_VIDEODRIVER="dummy",
            SDL_AUDIODRIVER="dummy",
        ),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=30,
        check=True,
    )
    (out / "unowned.log").write_bytes(proc.stdout)
    assert b"UNOWNED 6 6" in proc.stdout


if __name__ == "__main__":
    main()
