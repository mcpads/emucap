#!/usr/bin/env python3
"""Compare Z80 PSG reads before and after native cartridge relocation with held joystick inputs."""

import argparse
import os
from pathlib import Path
import struct
import subprocess
import tempfile


def cartridge(path):
    image = bytearray(16384)
    image[:4] = b"AB\x10\x40"
    code = bytearray([0xF3])  # DI

    def select(register):
        code.extend([0x3E, register, 0xD3, 0xA0])

    def write(register, value):
        select(register)
        code.extend([0x3E, value, 0xD3, 0xA1])

    def read(slot):
        pc = 0x4010 + len(code)
        code.extend([0xDB, 0xA2, 0x32, slot, 0xC1])  # IN A,($A2); LD ($C1xx),A
        return pc

    write(7, 0xBF)  # PSG port A input, port B output
    write(0, 0x53)
    write(15, 0)
    select(14)
    first = read(0)
    second = read(1)
    write(15, 0x40)
    select(14)
    other = read(2)
    select(0)
    tone = read(3)
    end = 0x4010 + len(code)
    code.extend([0x18, 0xFE])
    image[16 : 16 + len(code)] = code
    path.write_bytes(image)
    return [first, second, other, tone, end]


def check_native(rows, mode, pcs):
    if mode not in ("replay", "observe"):
        assert rows == ["PASS"], rows
        return
    stored = list(map(int, rows[-2].split()))
    originals = [0x36, 0x36, 0x29]
    supplied = [0x3E, 0x2D, 0x1B] if mode == "replay" else originals
    assert len(rows) == 5 and stored[3] == 0x53
    for i, line in enumerate(rows[:3]):
        *fields, cpu = line.split()
        sequence, owner, tick, address, port, pins, word, fixed, response, address_mode = map(
            int, fields
        )
        data = bytes.fromhex(cpu)
        assert len(data) == 92 and address_mode == 0
        n, start, pc, opcode, af = struct.unpack_from("<QQHBH", data)
        next_n, end, next_pc, next_opcode, next_af = struct.unpack_from(
            "<QQHBH", data, 46
        )
        assert (sequence, owner, pc, opcode) == (i, n, pcs[i], 0xDB)
        assert (next_n, next_pc, next_opcode) == (n + 1, pc + 2, 0x32)
        assert start <= tick <= end and address == ((af >> 8) << 8 | 0xA2)
        assert port == int(i == 2) and pins == originals[i] and word == supplied[i]
        assert response == word | fixed and response == next_af >> 8 == stored[i]
        if i == 0:
            assert n == 0
    print(mode, "three Z80-owned PSG reads", bytes(stored).hex())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--machine", default="C-BIOS_MSX2+")
    parser.add_argument(
        "--firmware", type=Path, help="directory of native openMSX system ROMs"
    )
    parser.add_argument(
        "--psg-trace",
        action="store_true",
        help="also exercise native read capture and ordered replay",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-msx-psg-") as temp:
        root = Path(temp)
        results = []
        modes = ["original", "restored"]
        if args.psg_trace:
            modes.extend(
                ["observe", "replay", "short", "surplus", "swapped", "overflow"]
            )
        for mode in modes:
            home = root / mode
            home.mkdir()
            if args.firmware:
                (home / "systemroms").symlink_to(args.firmware.resolve(strict=True))
            rom = home / "guest.rom"
            pcs = cartridge(rom)
            result = home / "result.txt"
            env = dict(
                os.environ,
                HOME=str(home),
                OPENMSX_HOME=str(home),
                OPENMSX_USER_DATA=str(home),
                SDL_VIDEODRIVER="dummy",
                SDL_AUDIODRIVER="dummy",
                RESULT=str(result),
                SAVE=str(root / "opening.state"),
                CART=str(rom),
                MODE=mode,
                PCS=" ".join(map(str, pcs)),
            )
            proc = subprocess.run(
                [
                    args.native.resolve(),
                    "-machine",
                    args.machine,
                    "-cart",
                    rom,
                    "-script",
                    Path(__file__).resolve().parents[3] / "adapters/openmsx/tests/saved-psg-reads.tcl",
                ],
                env=env,
                capture_output=True,
                text=True,
                timeout=45,
            )
            assert proc.returncode == 0 and result.exists(), (
                proc.returncode,
                proc.stderr,
            )
            rows = result.read_text().splitlines()
            assert rows and rows[-1] == "PASS", (rows, proc.stderr)
            if mode not in ("original", "restored"):
                check_native(rows, mode, pcs)
                rom.unlink()
                continue
            samples = [list(map(int, line.split())) for line in rows[:-2]]
            assert [row[0] for row in samples] == pcs and all(
                b[1] > a[1] for a, b in zip(samples, samples[1:])
            )
            stored = list(map(int, rows[-2].split()))
            assert [word & 63 for word in stored[:3]] == [0x3E, 0x2D, 0x1B], stored
            assert stored[3] == 0x53, stored
            # The following breakpoint sees the read value in A for the first pair;
            # RAM preserves every response after later instructions overwrite A.
            assert samples[1][2] == stored[0] and samples[-1][2] == stored[-1]
            results.append((samples, stored))
            rom.unlink()
        assert results[0] == results[1], results
        print(
            args.machine,
            "matched PC/tick/A at",
            len(pcs),
            "boundaries; guest RAM",
            bytes(stored).hex(),
        )


if __name__ == "__main__":
    main()
