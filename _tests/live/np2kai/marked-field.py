#!/usr/bin/env python3
"""Compare uninterrupted IA-32 decode rows with a marked native restore in a new process."""
import argparse
import ctypes as C
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile

from libretro_fixture import open_game
from processor_clock import ROOT, fixture


def capture(core):
    begin = (C.c_uint64 * 4)()
    end = (C.c_uint64 * 5)()
    assert core.emucap_np2_record_position(begin, 4) == 1
    assert core.emucap_np2_record_start(C.c_uint64(begin[0]), 400000, begin, 4) == 1
    core.retro_run()
    assert core.emucap_np2_record_finish(end, 5) == 1
    assert end[0] == begin[0] + 1 and end[1] == begin[1] and end[2] - begin[2] == end[4]
    digest = hashlib.sha256()
    first = None
    for i in range(0, end[4], 256):
        n = min(end[4] - i, 256)
        buffer = (C.c_ubyte * (200 * n))()
        assert core.emucap_np2_record_part(i, n, buffer, len(buffer)) == n
        for j, (ordinal, row) in enumerate(struct.iter_unpack("<Q192s", bytes(buffer))):
            assert ordinal == begin[2] + i + j
            digest.update(row)
            if first is None:
                first = row.hex()
    assert core.emucap_np2_record_clear() == 1 and first
    return dict(frame=begin[0], tick=begin[3], close_tick=end[3], rows=end[4],
                first=first, sha256=digest.hexdigest())


def witness(args):
    folder = args.root / args.role
    folder.mkdir()
    disk, firmware = fixture(folder)
    system = folder / "system"
    system.mkdir()
    firmware.rename(system / "np2kai")
    code = folder / "guest.bin"
    if args.disk:
        shutil.copyfile(args.disk, disk)
    else:
        subprocess.run(["nasm", "-f", "bin", ROOT / "adapters/np2kai/tests/dispatch-fixture.asm",
                        "-o", code], check=True)
        with disk.open("r+b") as output:
            output.seek(4096)
            output.write(code.read_bytes())
    initial_disk = hashlib.sha256(disk.read_bytes()).digest()
    os.chdir(folder)
    core, callbacks, video = open_game(args.core, system, folder, disk, fixed_rtc=True)
    try:
        core.retro_run()
        core.emucap_np2_marked_size.restype = C.c_size_t
        core.emucap_np2_save_marked.argtypes = [C.c_void_p, C.c_size_t]
        core.emucap_np2_restore_marked.argtypes = [C.c_void_p, C.c_size_t,
                                                    C.POINTER(C.c_uint64), C.c_uint32]
        save = args.root / "source.state"
        pos = (C.c_uint64 * 4)()
        if args.role == "source":
            assert core.emucap_np2_marked_size() == 0
            if args.disk:
                for _ in range(600):
                    core.retro_run()
            else:
                for i in range(1024):
                    core.retro_run()
                    if i % 8 == 0:
                        regs = (C.c_ubyte * 128)()
                        assert core.emucap_np2_get_regs(regs)
                        pc = struct.unpack_from("<I", regs, 32)[0] + struct.unpack_from("<I", regs, 52)[0]
                        if 0x1fc00 <= pc < 0x1fc00 + code.stat().st_size:
                            break
                else:
                    raise AssertionError("fixture disk never executed")
            assert core.emucap_np2_record_position(pos, 4) == 1
            before = list(pos)
            size = core.emucap_np2_marked_size()
            assert 0 < size < 128 * 1024**2, size
            raw = (C.c_ubyte * size)()
            assert core.emucap_np2_save_marked(raw, size - 1) == 0
            assert core.emucap_np2_save_marked(raw, size) == 1
            assert core.emucap_np2_record_position(pos, 4) == 1 and list(pos) == before
            assert hashlib.sha256(disk.read_bytes()).digest() == initial_disk, "saved medium differs from the independent launch"
            save.write_bytes(bytes(raw))
        else:
            raw = save.read_bytes()
            assert not (args.root / "source" / disk.name).exists()
            assert core.emucap_np2_restore_marked(raw, len(raw), pos, 4) == 1
            assert pos[2] == 0
        records = [capture(core), capture(core)]
        (args.root / (args.role + ".json")).write_text(json.dumps(records))
        if args.role == "restore2":
            # Change the protected EIP in the native fence section after a good run.
            offset = raw.index(b"NPIA32F1") + 24
            altered = bytearray(raw)
            altered[offset] ^= 1
            assert core.emucap_np2_restore_marked(bytes(altered), len(altered), pos, 4) == 0

    finally:
        core.retro_unload_game()
        core.retro_deinit()
    if args.role == "source":
        disk.unlink()


def run(core, disk):
    with tempfile.TemporaryDirectory(prefix="np2kai-marked-") as temp:
        root = Path(temp).resolve()
        sets = []
        for role in ("source", "restore1", "restore2"):
            subprocess.run([sys.executable, Path(__file__).resolve(), core, "--root", root,
                            "--role", role, *(["--disk", disk] if disk else [])], check=True, stdout=sys.stderr)
            sets.append(json.loads((root / (role + ".json")).read_text()))
        assert sets[0] == sets[1] == sets[2], sets
        return dict(core_sha256=hashlib.sha256(core.read_bytes()).hexdigest(), restored_generations=2,
                    medium_sha256=hashlib.sha256(disk.read_bytes()).hexdigest() if disk else None,
                    fields=sets[0], state_bytes=(root / "source.state").stat().st_size)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("core", type=Path)
    parser.add_argument("--disk", type=Path, help="optional original HDI copied into each independent launch")
    parser.add_argument("--root", type=Path)
    parser.add_argument("--role", choices=["source", "restore1", "restore2"])
    args = parser.parse_args()
    args.core = args.core.resolve(strict=True)
    if args.disk:
        args.disk = args.disk.resolve(strict=True)
    if args.role:
        witness(args)
    else:
        print(json.dumps(run(args.core, args.disk), indent=2))
