#!/usr/bin/env python3
"""Prove restore-M1 and cartridge relocation through independent native openMSX processes."""
import argparse
import gzip
import hashlib
import os
import subprocess
import xml.etree.ElementTree as ET
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--native", required=True, type=Path)
parser.add_argument("--output", required=True, type=Path)
args = parser.parse_args()
root = args.output.resolve()
root.mkdir(parents=True)
media = bytearray(16384)
media[:4] = bytes.fromhex("41421040")
media[16:22] = bytes.fromhex("f33e123c18fd")  # DI; LD A,12h; INC A; JR to INC A.
saved = root / "original.state"
for mode in ("save", "restore", "wrong-bytes", "wrong-mapper", "divert"):
    d = root / mode
    d.mkdir()
    cart = d / "generated.rom"
    image = media.copy()
    if mode == "wrong-bytes":
        image[-1] ^= 1
    cart.write_bytes(image)
    env = dict(
        os.environ,
        HOME=str(d),
        OPENMSX_HOME=str(d),
        OPENMSX_USER_DATA=str(d),
        SDL_VIDEODRIVER="dummy",
        SDL_AUDIODRIVER="dummy",
        RESULT=str(d / "result"),
        MODE=mode,
        CART=str(cart),
        SAVE=str(saved),
    )
    command = [args.native.resolve(), "-machine", "C-BIOS_MSX2+", "-cart", cart]
    if mode == "wrong-mapper":
        command += ["-romtype", "Normal4000"]
    command += ["-script", Path(__file__).resolve().parents[3] / "adapters/openmsx/tests/saved-first-m1.tcl"]
    with (d / "native.log").open("wb") as log:
        subprocess.run(
            command,
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=35,
            check=True,
        )
    result = (d / "result").read_text()
    assert result.splitlines()[-1] == "PASS", (
        mode,
        result,
        (d / "native.log").read_text(),
    )
    if mode == "save":
        xml = ET.fromstring(gzip.decompress(saved.read_bytes()))
        rom = xml.find(
            "machine/extensions/item/config/extension/devices/primary/secondary/ROM/rom"
        )
        assert rom.findtext("resolvedSha1") == hashlib.sha1(image).hexdigest()
        assert Path(rom.findtext("resolvedFilename")) == cart
        cart.unlink()  # Later cold launches must work even with the original path gone.
    print(mode, result.strip())
