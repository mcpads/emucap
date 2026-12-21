"""Exercise RP2A03 code in all four internal RAM mirrors, including a cold save reload."""

import argparse
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from support import ROOT, default_binary


def cartridge(path, *, repeat=False):
    prg = bytearray([0xEA]) * 16384
    body = bytes.fromhex(
        "78 d8 a2 ff 9a a2 00 "  # stack, X=0
        "a9 e8 8d 00 02 a9 60 8d 01 02 20 00 02 "  # INX; RTS
        "a9 e8 8d 00 0a 20 00 12 "  # different writer, same physical byte
        "a9 02 8d 14 40 4c 00 81"  # OAM reads page 02 (including opcode)
    )
    prg[: len(body)] = body
    prg[0x100:0x10E] = bytes.fromhex("20 00 1a a9 ca 8d 00 12 20 00 0a 4c 00 82")
    if repeat:
        prg[0x200:0x206] = bytes.fromhex("20 00 1a 4c 00 82")
    else:
        prg[0x200:0x203] = bytes.fromhex("4c 00 82")
    prg[-6:] = struct.pack("<HHH", 0x8200, 0x8000, 0x8200)
    path.write_bytes(b"NES\x1a" + bytes([1, 1]) + bytes(10) + prg + bytes(8192))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    parser.add_argument("--exclude-uxrom", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="nes-wram-fetch-") as work:
        out = Path(work)
        app = out / "portable"
        binary = args.binary.resolve()
        shutil.copytree(binary.parent, app, symlinks=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json", app / "settings.json"
        )
        rom = out / "alias.nes"
        cartridge(rom)
        phases = ["capture", "restore"] + (["excluded"] if args.exclude_uxrom else [])
        for phase in phases:
            if phase == "excluded":
                raw = bytearray(rom.read_bytes())
                raw[4], raw[6] = 2, 0x20
                raw[16:16] = raw[16 : 16 + 16384]
                rom.write_bytes(raw)
            subprocess.run(
                [
                    app / binary.name,
                    "--testRunner",
                    "--timeout=15",
                    "--donotSaveSettings",
                    "--debug.scriptWindow.allowIoOsAccess=true",
                    Path(__file__).with_suffix(".lua"),
                    rom,
                ],
                env=dict(
                    os.environ,
                    NES_WRAM_PHASE=phase,
                    NES_WRAM_OUT=work,
                    NES_WRAM_LEDGER=str(ROOT / "adapters/mesen2/emucap_nes_wram.lua"),
                ),
                timeout=30,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            actual = (out / (phase + ".tsv")).read_text().splitlines()
            if phase == "excluded":
                assert actual == ["unavailable"], actual
                print("UxROM excluded")
                continue
            expected = ["512\t232\t0", "4608\t232\t1", "6656\t232\t2", "2560\t202\t3"]
            assert actual == (expected if phase == "capture" else expected[2:]), actual
            print(phase, actual)


if __name__ == "__main__":
    main()
