"""Locate the first serviced RP2A03 opcode across an external UxROM state restore."""

import argparse
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from support import ROOT, default_binary


def cartridge(path, trainer, dma):
    prg = bytearray([0xFF]) * 0x10000
    prg[0x4000:0x4005] = bytes.fromhex("a2 a5 86 01 60")  # bank 1
    prg[0x8000:0x8005] = bytes.fromhex("a9 5a 85 00 60")  # bank 2
    if dma:
        # OAM DMA is pending at the following opcode fetch. Bank 1 parks without DMA.
        prg[0x8000:0x800A] = bytes.fromhex("a9 c0 8d 14 40 a9 5a 85 00 60")
        prg[0x4000:0x400A] = bytes.fromhex("ea ea ea ea ea a2 a5 86 01 60")
    # Bank 0 mirrors the bytes at the save anchor without ever being selected.
    prg[:10] = prg[0x8000:0x800A]
    reset = bytes.fromhex(
        "78 d8 a2 ff 9a a9 02 8d 00 ff 20 00 80 a9 01 8d 00 ff 20 00 80 4c 15 c0"
    )
    prg[0xC000 : 0xC000 + len(reset)] = reset
    prg[-6:] = struct.pack("<HHH", 0xC000, 0xC000, 0xC000)
    header = b"NES\x1a" + bytes([4, 1, 0x24 if trainer else 0x20]) + bytes(9)
    path.write_bytes(header + (bytes(512) if trainer else b"") + prg + bytes(8192))


FIELDS = "addr value offset pc a x y ps sp tick master fetches epoch boundaries frame".split()


def read_rows(path):
    rows = {}
    for line in path.read_text().splitlines():
        kind, *fields = line.split("\t")
        assert kind not in rows
        rows[kind] = dict(zip(FIELDS, map(int, fields), strict=True))
    return rows


def run_native(binary, rom, phase, pc, frame=0, *, direct_pad=False):
    subprocess.run(
        [
            binary,
            "--testRunner",
            "--timeout=15",
            "--donotSaveSettings",
            *(["--nes.port1.type=NesController"] if direct_pad else []),
            "--debug.scriptWindow.allowIoOsAccess=true",
            Path(__file__).with_suffix(".lua"),
            rom,
        ],
        env=dict(
            os.environ,
            EMUCAP_NES_SAVE_TEST=str(rom.parent),
            EMUCAP_NES_SAVE_PHASE=phase,
            EMUCAP_NES_SAVE_PC=str(pc),
            EMUCAP_NES_SAVE_FRAME=str(frame),
            EMUCAP_NES_SAVE_PAD="1" if direct_pad else "0",
        ),
        check=True,
        timeout=30,
    )


def check(binary, work, trainer, dma):
    work.mkdir()
    rom = work / "banks.nes"
    cartridge(rom, trainer, dma)
    for phase in ("capture", "restore"):
        run_native(binary, rom, phase, 0x8005 if dma else 0x8000)
    original = read_rows(work / "capture.tsv")
    restored = read_rows(work / "restore.tsv")
    assert (
        list(original) == ["before", "saved", "fetch", "next"]
        and original["before"] == original["saved"]
    )
    assert list(restored) == ["park", "loaded", "dispatch", "fetch", "next"], restored
    saved, parked, loaded = original["saved"], restored["park"], restored["loaded"]
    dispatch, fetch, following = (restored[k] for k in ("dispatch", "fetch", "next"))
    pc = 0x8005 if dma else 0x8000
    assert parked["pc"] == saved["pc"] == pc
    assert parked["offset"] == pc - 0x4000 and parked["value"] == 0xA2
    assert saved["offset"] == pc and saved["value"] == 0xA9
    base = 16 + (512 if trainer else 0)
    image = rom.read_bytes()
    assert image[base + fetch["offset"]] == fetch["value"] == 0xA9
    assert image[base + parked["offset"]] == parked["value"]
    for row in (loaded, dispatch):
        assert all(
            row[k] == saved[k] for k in "pc a x y ps sp tick master frame".split()
        )
    assert loaded["epoch"] == parked["epoch"] + 1
    assert all(row["epoch"] == loaded["epoch"] for row in (dispatch, fetch, following))
    for key in ("fetches", "boundaries"):
        assert loaded[key] == dispatch[key] == fetch[key]
        assert following[key] == fetch[key] + 1
    for key in ("fetch", "next"):
        assert all(
            original[key][field] == restored[key][field]
            for field in FIELDS
            if field not in {"epoch", "fetches", "boundaries"}
        )
    assert dispatch["addr"] == pc + 2 and dispatch["value"] == 0x86
    assert fetch["pc"] == fetch["addr"] == fetch["offset"] == pc
    assert following["pc"] == following["addr"] == pc + 2
    assert following["a"] == 0x5A and following["value"] == 0x85
    cycles = fetch["tick"] - saved["tick"]
    master_ticks = fetch["master"] - saved["master"]
    assert (cycles, master_ticks) == ((514, 6161) if dma else (1, 5))
    print(
        f"trainer={trainer} dma={dma} pc={pc:#06x} file={base + pc:#07x} "
        f"boundary_to_fetch={cycles} CPU cycles/{master_ticks} master ticks"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-nes-restore-") as directory:
        work = Path(directory)
        source = args.binary.resolve()
        app = work / "portable"
        shutil.copytree(source.parent, app, symlinks=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json", app / "settings.json"
        )
        for trainer, dma in (
            (False, False),
            (True, False),
            (False, True),
            (True, True),
        ):
            check(app / source.name, work / f"{trainer}-{dma}", trainer, dma)


if __name__ == "__main__":
    main()
