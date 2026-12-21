"""Relink an already built candidate with a test-only observer and verify a generated 68000 cartridge."""

import argparse
import os
from pathlib import Path
import runpy
import struct
import subprocess

from native_probe import link_probe

HERE = Path(__file__).resolve().parent


def cartridge(path):
    runpy.run_path(str(HERE / "md-processor-clock.py"))["fixture"](path)
    image = bytearray(path.read_bytes())
    code = bytearray()

    def write(address, value):
        code.extend(struct.pack(">HHI", 0x13FC, value, address))

    def read(address, word=False):
        opcode = 0x33F9 if word else 0x13F9
        code.extend(
            struct.pack(">HII", opcode, 0xA10002 if word else 0xA10003, address)
        )

    write(0xA10009, 0x40)
    write(0xA10003, 0x40)
    read(0xFF0000)
    read(0xFF0001)
    for _ in range(2):
        write(0xA10003, 0)
        write(0xA10003, 0x40)
    read(0xFF0002, True)
    read(0xFF0004)
    write(0xA10003, 0)
    read(0xFF0005)
    # 4,096 DBF iterations exceed the native pad timeout.
    code.extend(bytes.fromhex("343c 0fff 51ca fffe"))
    read(0xFF0006)
    read(0xFF0007)
    code.extend(bytes.fromhex("2039 00ff0000 2239 00ff0004 4ef9 00000500"))
    image[0x200 : 0x200 + len(code)] = code
    image[0x500:0x502] = bytes.fromhex("60fe")
    struct.pack_into(
        ">H",
        image,
        0x18E,
        sum(n[0] for n in struct.iter_unpack(">H", image[0x200:])) & 0xFFFF,
    )
    path.write_bytes(image)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="configured, built Mednafen root")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(exist_ok=True)
    link_probe(args.source, out / "pad-probe", HERE / "md-pad-probe.cpp")
    rom = out / "pad.bin"
    cartridge(rom)
    home = out / "home"
    home.mkdir(exist_ok=True)
    env = dict(
        os.environ,
        MEDNAFEN_HOME=str(home),
        SDL_AUDIODRIVER="dummy",
        SDL_VIDEODRIVER="dummy",
    )
    for device in ("gamepad6", "gamepad"):
        proc = subprocess.run(
            [
                out / "pad-probe",
                "-sound",
                "0",
                "-vdriver",
                "softfb",
                "-md.input.port1",
                device,
                rom,
            ],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=30,
        )
        (out / (device + ".log")).write_bytes(proc.stdout)
        proc.check_returncode()
        lines = proc.stdout.decode(errors="replace").splitlines()
        rows = [list(map(int, s.split()[1:])) for s in lines if s.startswith("PAD ")]
        (ram,) = [s.split()[1:] for s in lines if s.startswith("RAM ")]
        if device == "gamepad":
            assert not rows and ram[2:] == ["0", "0", "0", "0"], ram
            continue
        assert len(rows) == 14 and all(r[-1] for r in rows), rows
        assert [r[0] for r in rows] == list(range(len(rows)))
        assert all(a[2] < b[2] and a[3] < b[3] for a, b in zip(rows, rows[1:]))
        polls = [r for r in rows if r[6] == 0]
        assert [r[1] for r in polls] == list(range(7))
        assert [r[7] for r in polls] == [1, 1, 2, 1, 1, 1, 1]
        assert [r[14] for r in polls] == [3, 3, 7, 7, 8, 0, 0], polls
        assert [r[9] for r in polls] == [0x7E, 0x7D, 0x7E, 0x7D, 0x3F, 0x33, 0x30]
        response = bytes(v for r in polls for v in [r[9]] * r[7])
        assert response.hex() == ram[0] + ram[1]
        assert ram[2:] == ["14", "7", "1", "14"], ram
        print(device, ram, [r[9] for r in polls])


if __name__ == "__main__":
    main()
