#!/usr/bin/env python3
"""Check the first actual IA-32 decoder row and irreversible launch-only admission."""

import argparse
import ctypes as C
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from libretro_fixture import open_game

from processor_clock import fixture


def run(core, action):
    with tempfile.TemporaryDirectory(prefix="np2kai-cold-") as tmp:
        d = Path(tmp)
        disk, fw = fixture(d)
        system = d / "system"
        system.mkdir()
        fw.rename(system / "np2kai")
        so, callbacks, video = open_game(core, system, d, disk, fixed_rtc=True)
        open_pos = (C.c_uint64 * 4)()
        close = (C.c_uint64 * 5)()

        def observe(cap):
            return so.emucap_np2_record_launch(cap, open_pos, 4)

        assert observe(0) == 0
        so.retro_run()
        assert not video
        print("native origin", list(open_pos), observe(0), list(open_pos), flush=True)
        assert observe(0) == 1 and list(open_pos)[::2] == [0, 0] and open_pos[3] == 0
        assert so.emucap_np2_record_position(open_pos, 4) == 0
        if action == "write":
            assert so.emucap_np2_write_memory(0x5000, C.c_char_p(b"\xa5"), 1) == 1
            assert observe(0) == 0
        elif action == "reset":
            so.retro_reset()
            assert observe(0) == 0
        elif action == "advance":
            so.retro_run()
            assert observe(0) == 0
        else:
            assert observe(400000) == 1 and observe(0) == 0
            so.retro_run()
            assert len(video) == 1
            assert so.emucap_np2_record_finish(close, 5) == 1
            buf = (C.c_ubyte * 200)()
            assert so.emucap_np2_record_part(0, 1, buf, 200) == 1
            row = struct.unpack("<QQ40I24s", bytes(buf))
            first = dict(
                ordinal=row[0],
                tick=row[1],
                pc=row[3],
                eip=row[2],
                cs=row[17],
                cs_base=row[23],
                mask=row[41],
                bytes=row[-1][: row[36]].hex(),
            )
            assert (
                first["pc"] == 0xFFFF0
                and first["cs"] == 0xF000
                and first["cs_base"] == 0xF0000
                and first["eip"] == 0xFFF0
                and row[:2] == (0, 0)
            ), first
            assert list(close)[0] == 1 and close[4] > 0 and close[2] == close[4]
            print(json.dumps(dict(first=first, closing=list(close))), flush=True)
        so.retro_unload_game()
        so.retro_deinit()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--core", type=Path, required=True)
    p.add_argument("--case", choices=["capture", "write", "reset", "advance"])
    a = p.parse_args()
    if a.case:
        run(a.core.resolve(), a.case)
    else:
        for case in ("capture", "write", "reset", "advance"):
            subprocess.run(
                [sys.executable, __file__, "--core", a.core, "--case", case], check=True
            )
