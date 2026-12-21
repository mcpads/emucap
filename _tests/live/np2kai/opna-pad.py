#!/usr/bin/env python3
"""Compare native OPNA reads, IA-32 decoder rows and the bytes stored by the guest."""
import argparse
import ctypes as C
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from libretro_fixture import open_game
from processor_clock import ROOT, fixture


def observe(core, plan, *, suffix=False):
    cpu_start = (C.c_uint64 * 4)()
    pad_start = (C.c_uint64 * 4)()
    pad_end = (C.c_uint64 * 5)()
    cpu_end = (C.c_uint64 * 5)()
    assert core.emucap_np2_record_position(cpu_start, 4) == 1
    assert core.emucap_np2_opna_position(pad_start, 4) == 1, "PC-9801-86 unavailable"
    assert core.emucap_np2_record_start(C.c_uint64(cpu_start[0]), 400000, cpu_start, 4) == 1
    assert core.emucap_np2_opna_start(plan, len(plan or b""), (2 if suffix else int(plan is not None))) == 1
    core.retro_run()
    assert core.emucap_np2_record_finish(cpu_end, 5) == 1
    try:
        if core.emucap_np2_opna_finish(pad_end, 5) != 1:
            return None
        count = pad_end[4]
        assert 2 <= count <= 256 and count == pad_end[2] - pad_start[2]
        out = (C.c_ubyte * (count * 40))()
        assert core.emucap_np2_opna_part(0, count, out, len(out)) == count
        proof = []
        for i, (ordinal, owner, tick, pc, port, selector, native, applied, replay, pad) in enumerate(
            struct.iter_unpack("<3Q3I4B", bytes(out))
        ):
            assert ordinal == pad_start[2] + i and selector & 0x40 == 0 and port == 0x18a and pad == 0
            assert cpu_start[2] <= owner < cpu_end[2] - 1
            pair = (C.c_ubyte * 400)()
            assert core.emucap_np2_record_part(owner - cpu_start[2], 2, pair, 400) == 2
            before, after = list(struct.iter_unpack("<2Q40I24s", bytes(pair)))
            assert before[0] == owner and before[3] == pc and before[-1][0] == 0xec
            assert before[1] <= tick <= after[1] and after[2] == before[2] + 1
            assert after[9] & 255 == applied and after[-1][:2] == b"\x88\x07"
            assert applied == (native if plan is None else (native & 0xc0) | plan[i])
            assert replay == (plan is not None)
            byte = (C.c_ubyte * 1)()
            assert core.emucap_np2_peek_memory(0x26000 + (before[12] & 255), byte, 1) == 1
            assert byte[0] == applied
            proof.append((owner - cpu_start[2], tick, pc, native, applied))
        return proof
    finally:
        assert core.emucap_np2_record_clear() == 1


def run(path, root):
    disk, firmware = fixture(root)
    system = root / "system"
    system.mkdir()
    firmware.rename(system / "np2kai")
    code = root / "guest.bin"
    subprocess.run(["nasm", "-f", "bin", ROOT / "adapters/np2kai/tests/opna-pad.asm", "-o", code], check=True)
    with disk.open("r+b") as output:
        output.seek(4096)
        output.write(code.read_bytes())
    os.chdir(root)
    core, callbacks, _ = open_game(path, system, root, disk, fixed_rtc=True)
    core.emucap_np2_marked_size.restype = C.c_size_t
    try:
        for _ in range(1024):
            core.retro_run()
            regs = (C.c_ubyte * 128)()
            if core.emucap_np2_get_regs(regs):
                pc = struct.unpack_from("<I", regs, 32)[0] + struct.unpack_from("<I", regs, 52)[0]
                if 0x1fc00 <= pc < 0x1fc00 + code.stat().st_size:
                    break
        else:
            raise AssertionError("generated disk did not boot")
        n = core.emucap_np2_marked_size()
        assert n > 0
        raw = (C.c_uint8 * n)()
        assert core.emucap_np2_save_marked(raw, n) == 1
        pos = (C.c_uint64 * 4)()
        baseline = observe(core, None)
        assert baseline
        mask = [0x3e, 0x2f, 0x1f, 0x3f]
        plan = bytes(mask[i % len(mask)] for i in range(len(baseline)))
        assert core.emucap_np2_restore_marked(raw, n, pos, 4) == 1
        replay = observe(core, plan)
        assert [r[:4] for r in baseline] == [r[:4] for r in replay]
        assert core.emucap_np2_restore_marked(raw, n, pos, 4) == 1
        assert observe(core, plan[:-1]) is None
        assert core.emucap_np2_restore_marked(raw, n, pos, 4) == 1
        assert observe(core, plan + bytes([63])) is None
        assert core.emucap_np2_restore_marked(raw, n, pos, 4) == 1
        assert observe(core, plan + bytes([63]), suffix=True) == replay
        assert core.emucap_np2_restore_marked(raw, n, pos, 4) == 1
        assert observe(core, plan[:-1], suffix=True) is None
        return dict(frame=pos[0], polls=len(replay), rows=replay, shortened_plan_rejected=True,
                    strict_extra_rejected=True, window_suffix_accepted=True, suffix_short_rejected=True)
    finally:
        core.retro_unload_game()
        core.retro_deinit()


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("core", type=Path)
    path = ap.parse_args().core.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="np2-opna-") as d:
        print(json.dumps(run(path, Path(d).resolve())))
