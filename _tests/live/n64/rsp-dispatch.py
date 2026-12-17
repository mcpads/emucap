#!/usr/bin/env python3
"""Run generated RSP scalar/vector guest code on the 0022 core and the optional cxd4 plugin."""
import argparse
import ctypes as C
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import traceback


def fixture(mixed_tasks=False):
    # MTC2 v1[0], VADD v3,v1,v1, MFC2 v3[0]; branch over a conflicting scalar write.
    micro = [
        0x24010012,
        0x48810800,
        0x4A0210AC,
        0x4A0108D0,
        0x48021800,
        0xAC020000,
        0x10000002,
        0x24040055,
        0x24040066,
        0xAC040004,
        0x0000000D,
    ]
    guest = [0x3C08A400, 0x3C0AA404, 0x3C0BA408, 0x24090001, 0xAD090FC0]
    for i, word in enumerate(micro):
        guest += [
            0x3C090000 | (word >> 16),
            0x35290000 | (word & 0xFFFF),
            0xAD091000 + 4 * i,
        ]
    # A minimal standalone RDP display list is provided for the bypass control.
    guest += [
        0x3C0C8000,
        0x3C0DDF00,
        0xAD8D1000,
        0x24091000,
        0xAD090FF0,
        0x24090008,
        0xAD090FF4,
    ]
    # Rewind SP PC each task and clear HALT/BROKE. DMEM writes are guest-observable.
    if mixed_tasks:
        loop = len(guest)
        for task_type in (2, 1):
            guest += [0x24090000 | task_type, 0xAD090FC0, 0xAD600000, 0x24090005, 0xAD490010]
        guest += [0x10000000 | ((loop - len(guest) - 1) & 0xFFFF), 0]
    else:
        guest += [0xAD600000, 0x24090005, 0xAD490010, 0x1000FFFC, 0]
    image = bytearray(0x20000)
    image[:4] = bytes.fromhex("80371240")
    image[0x3E] = 0x45
    image[0x20:0x34] = b"EMUCAP RSP DISPATCH "
    struct.pack_into(">" + str(len(guest)) + "I", image, 0x40, *guest)
    return bytes(image), micro


class ViArchive:
    """Read full native rows in pages while parked at consecutive VIs."""

    def __init__(self, core, rsp):
        self.core = core
        self.rsp = rsp
        self.opening = None
        self.rsp_open = None
        self.receipts = []

    def boundary(self, vi, rendered):
        assert self.core.DebugEmucapTraceBoundaryDomain() == 1
        fence = (C.c_uint64 * 4)()
        assert self.core.DebugEmucapTracePosition(fence, 4) == 1 and fence[0] == vi
        if self.opening is not None:
            closing = (C.c_uint64 * 5)()
            rc = self.core.DebugEmucapTraceFinish(closing, 5)
            first = self.opening
            assert fence[0] == first[0] + 1 and fence[1] == first[1]
            count = fence[2] - first[2]
            assert count > 1
            rsp = (C.c_uint64 * 5)()
            assert self.rsp.DebugEmucapRspFinish(rsp, 5) == 1
            assert list(rsp) == self.rsp_open
            page = (C.c_ubyte * (256 * 700))()
            receipt = dict(opening=first, closing=list(fence), rsp=list(rsp), renders=rendered)
            if not self.receipts:
                assert rc == -2 and self.core.DebugEmucapTracePart(0, 1, page, 700) == -2
                receipt["overflow"] = True
            else:
                assert rc == 1 and list(closing) == [*fence, count]
                digest = hashlib.sha256()
                tick = first[3]
                for offset in range(0, count, 256):
                    size = min(256, count - offset)
                    assert self.core.DebugEmucapTracePart(offset, size, page, size * 700) == size
                    raw = bytes(page)[:size * 700]
                    for row in range(size):
                        ordinal, current = struct.unpack_from("<QQ", raw, row * 700)
                        assert ordinal == first[2] + offset + row and tick <= current <= fence[3]
                        tick = current
                    digest.update(raw)
                receipt.update(rows=count, sha256=digest.hexdigest())
            self.receipts.append(receipt)
            assert self.core.DebugEmucapTraceClear() == 1
            self.rsp.DebugEmucapRspClear()
            self.opening = None
        if rendered and len(self.receipts) < 4:
            limit = 500_000 if self.receipts else 1
            opening = (C.c_uint64 * 4)()
            assert self.core.DebugEmucapTraceStart(vi, limit, opening, 4) == 1
            assert list(opening) == list(fence)
            self.opening = list(opening)
            rsp = (C.c_uint64 * 5)()
            assert self.rsp.DebugEmucapRspStart(1024, rsp, 5) == 1
            self.rsp_open = list(rsp)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--rsp", type=Path, required=True)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--stock-progress", action="store_true",
                    help="sample native VI and rendered callbacks after the bundled ROM boots")
    ap.add_argument("--stock-vi-archive", action="store_true",
                    help="record complete instruction rows at VIs after the last render")
    ap.add_argument("--stock-jitter-control", action="store_true",
                    help="enable the original PI/SI interrupt delay in the stock progress test")
    ap.add_argument("--hle-gfx", action="store_true")
    ap.add_argument("--task-context", action="store_true")
    ap.add_argument("--limit", type=int, default=64)
    a = ap.parse_args()
    if a.stock_vi_archive:
        a.stock_progress = True
    if a.stock_jitter_control and not a.stock_progress:
        ap.error("--stock-jitter-control requires --stock-progress")
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    os.environ["EMUCAP_N64_DISPLAY"] = "0"
    cfg = out / "config"
    data = out / "data"
    cfg.mkdir()
    data.mkdir()
    root = a.root.resolve()
    rom, micro = fixture(a.task_context)
    if a.stock_progress:
        assert not a.hle_gfx and not a.task_context
        os.environ["EMUCAP_N64_RSP_LLE"] = "repeatable"
        rom = (root / "m64p_test_rom.v64").read_bytes()
    else:
        (out / "guest.z64").write_bytes(rom)
    meta = json.loads((root / "emucap-mupen64plus-build.json").read_bytes())
    for name, h in meta["data_sha256"].items():
        shutil.copy2(root / name, data / name)
        assert hashlib.sha256((data / name).read_bytes()).hexdigest() == h
    core = C.CDLL(
        str(
            next(
                p
                for p in (
                    root / "libmupen64plus.dylib",
                    root / "libmupen64plus.so.2",
                    root / "mupen64plus.dll",
                )
                if p.exists()
            )
        )
    )
    ptr = C.c_void_p

    @C.CFUNCTYPE(None, ptr, C.c_int, C.c_char_p)
    def log(_, level, message):
        if level <= 2:
            f.write(message + b"\n")

    @C.CFUNCTYPE(None, ptr, C.c_int, C.c_int)
    def state(*args):
        pass

    def ok(n):
        assert n == 0, n

    def config(section, key, kind, val):
        h = ptr()
        ok(core.ConfigOpenSection(section, C.byref(h)))
        ok(core.ConfigSetParameter(h, key, kind, C.byref(C.c_int(val))))

    f = (out / "core.log").open("wb")
    ok(
        core.CoreStartup(
            0x020001, os.fsencode(cfg), os.fsencode(data), None, log, None, state
        )
    )
    config(b"Core", b"R4300Emulator", 1, 0)
    config(b"Core", b"EnableDebugger", 3, 1)
    if a.stock_vi_archive:
        config(b"Core", b"EmucapTraceOnVI", 3, 1)
    if a.stock_progress:
        config(b"Core", b"RandomizeInterrupt", 3, int(a.stock_jitter_control))
    ok(core.CoreDoCommand(1, len(rom), C.c_char_p(rom)))
    plugins = []
    for kind, path in [
        (2, next(root.glob("mupen64plus-video-rice.*"))),
        (4, next(root.glob("mupen64plus-input-sdl.*"))),
        (1, a.rsp.resolve()),
    ]:
        lib = C.CDLL(str(path))
        ok(lib.PluginStartup(ptr(core._handle), None, log))
        if kind == 1:
            config(b"rsp-cxd4", b"DisplayListToGraphicsPlugin", 3, int(a.hle_gfx))
            config(b"rsp-cxd4", b"AudioListToAudioPlugin", 3, 0)
            if a.stock_progress:
                for key in (b"WaitForCPUHost", b"SupportCPUSemaphoreLock"):
                    config(b"rsp-cxd4", key, 3, 0)
        plugins.append((kind, lib))
        ok(core.CoreAttachPlugin(kind, ptr(lib._handle)))
    rsp = plugins[-1][1]

    @C.CFUNCTYPE(None)
    def ready():
        core.DebugSetRunState(2)

    @C.CFUNCTYPE(None, C.c_uint32)
    def update(pc):
        core.DebugSetRunState(2)

    archive = ViArchive(core, rsp) if a.stock_vi_archive else None
    vis = 0
    renders = 0
    post_render_vis = 0
    samples = []

    def sample(boundary):
        last = (C.c_uint64 * 8)()
        pos = (C.c_uint64 * 5)()
        assert core.DebugEmucapLastDispatch(last, 8) == 1
        assert rsp.DebugEmucapRspPosition(pos, 5) == 1
        samples.append(dict(boundary=boundary, vi=vis, renders=renders, r4300=list(last), rsp=list(pos)))

    @C.CFUNCTYPE(None)
    def vi():
        nonlocal vis, post_render_vis
        vis += 1
        if archive:
            try:
                archive.boundary(vis, renders)
            except BaseException:
                errors.append(traceback.format_exc())
                core.CoreDoCommand(6, 0, None)
                return
        if a.stock_progress and not renders and vis >= 128:
            errors.append("stock ROM did not render within 128 VI callbacks")
            core.CoreDoCommand(6, 0, None)
        if a.stock_progress and renders:
            try:
                post_render_vis += 1
                if post_render_vis in (1, 2, 4, 8, 16, 32, 64):
                    sample("vi")
                if post_render_vis == 64:
                    core.CoreDoCommand(6, 0, None)
            except BaseException:
                errors.append(traceback.format_exc())
                core.CoreDoCommand(6, 0, None)

    ok(core.DebugSetCallbacks(ready, update, vi))
    errors = []
    result = {}

    @C.CFUNCTYPE(None, C.c_uint32)
    def frame(n):
        nonlocal renders
        try:
            if a.stock_progress:
                if archive:
                    assert core.DebugEmucapTracePosition((C.c_uint64 * 4)(), 4) == 0
                assert renders == n
                renders += 1
                sample("render")
                if renders == 2:
                    core.CoreDoCommand(6, 0, None)
                return
            p = (C.c_uint64 * 5)()
            assert rsp.DebugEmucapRspPosition(p, 5) == 1
            cpu = (C.c_uint64 * 4)()
            assert core.DebugEmucapTracePosition(cpu, 4) == 1
            if n == 0:
                result.update(open=list(p), cpu_open=list(cpu))
                start = rsp.DebugEmucapRspStartTasks if a.task_context else rsp.DebugEmucapRspStart
                if a.task_context:
                    assert core.DebugEmucapRspTaskContext((C.c_uint64 * 10)(), 10) == 0
                assert start(a.limit, p, 5) == 1
                return
            assert n == 1
            result.update(close=list(p), cpu_close=list(cpu))
            count = p[1] - result["open"][1]
            rc = rsp.DebugEmucapRspFinish(p, 5)
            assert rc == (-2 if count > a.limit else 1)
            buf = (C.c_uint32 * 178)()
            if count > a.limit:
                assert rsp.DebugEmucapRspRead(0, buf, 178) == 0
                result["loss"] = True
            elif a.hle_gfx:
                serviced = int(a.task_context)
                assert count == 10 * serviced and p[3] - result["open"][3] == 1
                assert p[2] - result["open"][2] == serviced
                if serviced:
                    span = (C.c_uint64 * 13)()
                    assert rsp.DebugEmucapRspReadTask(0, span, 13) == 1
                    assert span[12] == 2 and span[2] - span[1] == 10
                    assert rsp.DebugEmucapRspReadTask(1, span, 13) == 0
                    result["task_spans"] = [list(span)]
                result["bypassed"] = True
            else:
                tasks = 2 if a.task_context else 1
                idx = [0, 1, 2, 3, 4, 5, 6, 7, 9, 10] * tasks
                if a.task_context:
                    spans = []
                    span = (C.c_uint64 * 13)()
                    for j, kind in enumerate((2, 1)):
                        assert rsp.DebugEmucapRspReadTask(j, span, 13) == 1
                        assert list(span[:3]) == [result["open"][2] + j, result["open"][1] + j * 10,
                                                 result["open"][1] + (j+1) * 10], list(span)
                        assert span[3] == cpu[1] and result["cpu_open"][2] <= span[4] < cpu[2]
                        assert span[7] == (span[6] & 0x1fffffff)
                        assert span[8] == 0xad490010 and span[9] == 0 and span[12] == kind
                        assert span[5] <= span[11] <= cpu[3]
                        spans.append(list(span))
                    assert spans[0][4] < spans[1][4] and spans[0][6] + 20 == spans[1][6]
                    assert rsp.DebugEmucapRspReadTask(2, span, 13) == 0
                    result["task_spans"] = spans
                assert (
                    count == len(idx)
                    and p[2] - result["open"][2] == tasks
                    and p[3] == result["open"][3]
                )
                rows = []
                for i, j in enumerate(idx):
                    assert rsp.DebugEmucapRspRead(i, buf, 178) == 1
                    pc, op, slot = buf[:3]
                    assert (pc, op, slot) == (
                        0x04001000 + 4 * j,
                        micro[j],
                        int(j == 7),
                    ), (j, hex(pc), hex(op), slot)
                    rows.append(list(buf))
                assert rows[4][35 + 3 * 4] & 0xFFFF == 0x24 and rows[5][3 + 2] == 0x24
                assert rows[-1][3 + 4] == 0x55
                core.DebugMemRead32.restype = C.c_uint32
                assert [core.DebugMemRead32(0xA4000000 + x) for x in (0, 4)] == [
                    0x24,
                    0x55,
                ]
                result.update(rows=rows, guest_dmem=[0x24, 0x55])
            rsp.DebugEmucapRspClear()
        except BaseException:
            errors.append(traceback.format_exc())
        core.CoreDoCommand(6, 0, None)

    ok(core.CoreDoCommand(15, 0, C.cast(frame, ptr)))
    ok(core.CoreDoCommand(5, 0, None))
    for kind, lib in reversed(plugins):
        ok(core.CoreDetachPlugin(kind))
        ok(lib.PluginShutdown())
    ok(core.CoreDoCommand(2, 0, None))
    ok(core.CoreShutdown())
    f.close()
    assert not errors, errors
    if a.stock_progress:
        assert renders == 1 and post_render_vis == 64, (renders, post_render_vis)
        first, last = samples[0], samples[-1]
        assert first["boundary"] == "render" and last["vi"] - first["vi"] == 64
        assert first["r4300"][3] == 0x800fb5e8 and first["rsp"][1:3] == [1094627, 1], first
        assert all(row["rsp"] == first["rsp"] for row in samples)
        assert all(prev["r4300"][1] < curr["r4300"][1] and prev["r4300"][2] < curr["r4300"][2]
                   for prev, curr in zip(samples, samples[1:]))
        result.update(vertical_interrupts=vis, rendered_callbacks=renders, samples=samples,
                      randomize_interrupt=a.stock_jitter_control)
    if archive:
        assert len(archive.receipts) == 4 and archive.opening is None
        result["vi_archive"] = archive.receipts
    result.update(
        core_sha256=meta["core_sha256"],
        plugin_sha256=hashlib.sha256(a.rsp.read_bytes()).hexdigest(),
        media_sha256=hashlib.sha256(rom).hexdigest(),
    )
    (out / "result.json").write_text(json.dumps(result) + "\n")


if __name__ == "__main__":
    main()
