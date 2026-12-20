#!/usr/bin/env python3
"""Verify native PPSSPP restore from the generated renderer PRX.

Requires websocket-client, Pillow, xxhash and zstandard. Use --gui
--temporal to verify both images of the LCD persistence history ring.
The last negative case deliberately ends the private process after an
unverified guest apply.
"""
import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import time
from contextlib import contextmanager

import websocket
import xxhash
import zstandard
from PIL import Image


@contextmanager
def native(binary, image, out, backend, *, gui=False, temporal=False, no_vsync=False):
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    token = secrets.token_hex(24)
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = {**os.environ, "HOME": str(out), "XDG_CONFIG_HOME": str(out / "cfg"),
           "XDG_DATA_HOME": str(out / "data"), "SDL_AUDIODRIVER": "dummy",
           "EMUCAP_PPSSPP_MEMSTICK": str(out / "stick"), "EMUCAP_NATIVE_DEBUG_TOKEN": token,
           "EMUCAP_PPSSPP_GUEST_DISPATCH": "0", "EMUCAP_PPSSPP_RTC_MODE": "",
           "EMUCAP_PPSSPP_ASSET_ROOT": str(binary.parent / "assets")}
    extra = ["--no-save-config", "--resolution-scale=1"] if gui else []
    command = [str(binary), "--cpu=interpreter", "--graphics=" + backend, f"--debugger={port}",
               *extra, str(image)]
    if gui or temporal or no_vsync:
        gui_profile(out, temporal, no_vsync)
    with (out / "native.log").open("wb") as log:
        handle = subprocess.Popen(command, cwd=out, env=env, stdout=log, stderr=log)
    ws = None
    try:
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            if handle.poll() is not None:
                raise RuntimeError(f"native exited {handle.returncode} before attach")
            try:
                ws = websocket.create_connection(f"ws://127.0.0.1:{port}/debugger", timeout=30,
                    skip_utf8_validation=True, subprotocols=["debugger.ppsspp.org"], origin="https://emucap.invalid",
                    header=["Authorization: Bearer " + token])
                break
            except OSError:
                time.sleep(.05)
        if not ws:
            raise TimeoutError("native did not listen")
        seq = 0

        def call(event, **params):
            nonlocal seq
            seq += 1
            ws.send(json.dumps(dict(event=event, ticket=str(seq), **params)))
            deadline = time.monotonic() + 40
            while time.monotonic() < deadline:
                msg = json.loads(ws.recv())
                if msg.get("ticket") == str(seq):
                    if msg["event"] == "error":
                        raise RuntimeError(event + " " + msg["message"])
                    expected = "cpu.stepping" if event == "cpu.runUntil" else event
                    assert msg["event"] == expected, msg["event"]
                    return msg
            raise TimeoutError(event)

        for _ in range(400):
            try:
                if call("cpu.status")["stepping"]:
                    break
            except RuntimeError as error:
                if "CPU not started" not in str(error):
                    raise
            time.sleep(.025)
        else:
            raise TimeoutError("no initial CPU halt")
        yield call
    finally:
        if ws:
            try:
                ws.close(timeout=1)
            except (OSError, websocket.WebSocketException):
                pass
        if handle.poll() is None:
            handle.terminate()
            try:
                handle.wait(6)
            except subprocess.TimeoutExpired:
                handle.kill()
                handle.wait(6)
        (out / "exit.json").write_text(json.dumps({"pid": handle.pid, "returncode": handle.returncode}))


def read_memory(call, start, count):
    result = call("memory.read", address=start, size=count)
    raw = base64.b64decode(result["base64"], validate=True)
    assert len(raw) == count
    return raw


def screenshot(call):
    uri = call("emucap.screenshot")["uri"]
    assert uri.startswith("data:image/png;base64,")
    return Image.open(io.BytesIO(base64.b64decode(uri.split(",", 1)[1]))).convert("RGB")


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def memory(call):
    def hashed(start, size):
        result = hashlib.sha256()
        chunk = 1 << 22
        for offset in range(0, size, chunk):
            result.update(read_memory(call, start + offset, min(size - offset, chunk)))
        return result.hexdigest()

    return {"ram": hashed(0x08000000, 64 << 20), "vram": hashed(0x04000000, 2 << 20),
            "scratch": hashed(0x00010000, 16 << 10)}


def halted(call):
    cpu = call("cpu.status")
    assert cpu["stepping"] and not cpu["stop_pending"], cpu
    return {k: cpu[k] for k in ("pc", "ticks", "us", "clockHz")} | {
        "frame": call("emucap.pacing")["vblank"]}


def step(call, count):
    result = call("emucap.frameStep", count=count)
    assert result["state"] == "frozen" and result["status"] == "completed", result
    assert result["completed"] == result["end_vblank"] - result["start_vblank"] == count, result


def observe(call, check=True):
    before = halted(call)
    n = int.from_bytes(read_memory(call, 0x041A0480, 4), "little")
    pixels = screenshot(call)
    assert halted(call) == before
    if check:
        assert pixels.size == (480, 272)
        # The left rectangle was written on the preceding even frame.
        index = n + 1
        color = (index * 0x1109 + 0xff800000).to_bytes(4, "little")[:3]
        bg = bytes([4, 8, 16])
        width = 376 if n & 2 else 120
        row = bg * width + color * (480 - width)
        assert pixels.tobytes() == row * 272, (n, pixels.getcolors()[:8] if pixels.getcolors() else "many")
    return before | {"counter": n, "sha256": digest(pixels.tobytes())}


def parse_state(saved):
    # Pinned native state header, revision 5 with a 128 byte title.
    package = saved.read_bytes()
    revision, compression, length, size = struct.unpack_from("<4I", package)
    assert revision == 5 and compression == 2 and len(package) == 176 + length
    assert 100 < size <= 512 << 20
    payload = zstandard.ZstdDecompressor().decompress(package[176:], max_output_size=size)
    assert len(payload) == size and payload[:16] == b"SaveStart".ljust(16, b"\0")
    assert struct.unpack_from("<I", payload, 16)[0] == 9
    # SaveStart header, boot information and the managed RTC flag.
    size_offset = 20 + 16 + 8 + 1 + 1
    graph = size_offset + 4
    n = struct.unpack_from("<I", payload, size_offset)[0]
    assert 8 < n <= 192 << 20
    table = memoryview(payload)[graph:graph+n-8]
    assert xxhash.xxh3_64_intdigest(table) == struct.unpack_from("<Q", payload, graph+n-8)[0]
    assert xxhash.xxh3_64_intdigest(memoryview(payload)[graph+8+n:]) == struct.unpack_from("<Q", payload, graph+n)[0]
    pos = 0

    def words(count):
        nonlocal pos
        assert 0 <= count <= 256
        values = struct.unpack_from(f"<{count}I", table, pos)
        pos += 4 * count
        return values

    version, profile_len = words(2)
    assert version == 2
    profile = bytes(table[pos:pos+profile_len])
    pos += profile_len
    metadata = pos
    header = words(27)
    for width in (35, 35, 3):
        count = words(1)[0]
        assert count <= 256
        for _ in range(count):
            words(width)
    draw = words(13)
    words(20)  # previous uniforms, without host padding
    post_count, history_count = words(2)
    post, history = words(post_count), words(history_count)
    image_count = words(1)[0]
    assert 1 <= image_count <= 256
    first = pos
    planes = {}
    for expected in range(1, image_count + 1):
        index, w, h, fmt, layers, samples = words(6)
        assert index == expected and layers == samples == 1 and 0 < w <= 8192 and 0 < h <= 8192
        start = pos
        pos += w * h * (4, 8, 12, 12, 8)[fmt]
        assert pos <= len(table)
        planes[index] = {"size": [w, h], "format": fmt, "color": digest(table[start:start+w*h*4]),
                         "depth_stencil": digest(table[start+w*h*4:pos]) if fmt else None}
    assert pos == len(table)
    presentation = {"ring": [planes[i]["color"] for i in history], "index": draw[2], "vblank": draw[12],
                    "passes": [planes[i]["color"] for i in post],
                    "output": planes[draw[1]]["color"] if draw[1] else None}
    info = {"copy": header[4], "layout": header[8], "image_count": image_count, "bytes": n,
            "backend": struct.unpack_from("<I", profile)[0],
            "persistence": b"LCDPersistence" in profile,
            "planes": planes, "presentation": presentation}
    return info, (package[:176], payload, n, graph, graph + metadata, graph + first)


def damaged(case, original):
    prefix, payload, n, graph, metadata, first = original
    data = bytearray(payload)
    if case == "legacy":
        struct.pack_into("<I", data, 16, 4)
    elif case == "overflow":
        struct.pack_into("<I", data, graph - 4, 0xffffffff)
    elif case == "truncated":
        del data[graph+n-32:]
    elif case == "corrupt":
        data[first + 24] ^= 0x80
    elif case == "guest":
        data[-1] ^= 1
    elif case == "partial":
        # An internally corrupt guest stream with a valid envelope. Only
        # the final section marker is wrong, after guest state was applied.
        data[-1] ^= 1
        struct.pack_into("<Q", data, graph+n, xxhash.xxh3_64_intdigest(memoryview(data)[graph+8+n:]))
    else:
        offsets = {"reference": metadata + 4, "dimension": first + 4, "id": first, "format": first + 12,
                   "sample": first + 20, "profile": graph + 8}
        struct.pack_into("<I", data, offsets[case], 0xffffffff)
        struct.pack_into("<Q", data, graph+n-8, xxhash.xxh3_64_intdigest(memoryview(data)[graph:graph+n-8]))
    body = zstandard.ZstdCompressor(level=1).compress(data)
    return prefix[:8] + struct.pack("<II", len(body), len(data)) + prefix[16:] + body


def reject(call, filename, partial=False):
    try:
        call("savestate.load", path=str(filename))
    except RuntimeError as error:
        assert ("emucap renderer apply unverified" if partial else "emucap state preflight rejected") in str(error), str(error)
        return
    raise AssertionError("invalid restore acknowledged")


def check_rejections(call, out, original):
    step(call, 3)
    before = observe(call)
    witness = memory(call)
    cases = ["legacy", "overflow", "truncated", "corrupt", "guest", "reference",
             "dimension", "id", "format", "sample", "profile"]
    path = out / "invalid.ppst"
    for case in cases:
        path.write_bytes(damaged(case, original))
        reject(call, path)
        assert observe(call) == before, case
        print("preflight rejected", case, flush=True)
    assert memory(call) == witness
    path.write_bytes(damaged("partial", original))
    reject(call, path, True)
    print("incomplete application rejected", flush=True)
    return cases + ["partial"]


def gui_profile(out, temporal, no_vsync):
    ini = out / "stick/PSP/SYSTEM/ppsspp.ini"
    ini.parent.mkdir(parents=True)
    # GUI --debugger starts the guest running. This fixture requires the
    # boot halt before the first frame, even without a post-processing shader.
    config = ("[General]\nFirstRun = False\nAutoRun = False\n"
              "[Graphics]\nInternalResolution = 1\nMultiSampleLevel = 0\n")
    if no_vsync:
        config += "VerticalSync = False\n"
    if temporal:
        config += ("[PostShaderList]\nPostShader1 = LCDPersistence\n"
                   "[PostShaderSetting]\nLCDPersistenceSettingCurrentValue1 = 0.4\n")
    ini.write_text(config)


def check_ordered(call, out, temporal, negatives, read_all):
    assert call("emucap.pacing", unlimited=True)["percent"] == 0
    step(call, 10)
    before = observe(call)
    assert before["counter"] == 8
    memory_before = memory(call) if read_all else None
    saved = out / "origin.ppst"
    call("savestate.save", path=str(saved))
    assert observe(call) == before
    if read_all:
        assert memory(call) == memory_before
    info, original = parse_state(saved)
    assert any(p["depth_stencil"] for p in info["planes"].values()), info
    print("saved", info["image_count"], info["bytes"], before, flush=True)
    if temporal:
        history = info["presentation"]
        assert info["persistence"] and len(set(history["ring"])) == 2
        assert history["output"] == history["ring"][history["index"]]
        assert history["vblank"] == before["frame"]
        assert history["output"] != info["planes"][1]["color"]

    def sample():
        bound = observe(call)
        if temporal:
            replay = out / "replay.ppst"
            call("savestate.save", path=str(replay))
            state, _ = parse_state(replay)
            assert observe(call) == bound
            shown = state["presentation"]
            assert shown["vblank"] == bound["frame"]
            assert shown["output"] == shown["ring"][shown["index"]]
            bound["presentation"] = shown
        return bound

    rows = []
    for run, percent in enumerate([100, 100, 50, 400, 10000, 0, 1]):
        if run:
            step(call, 1)
            disturbed = observe(call)
            assert disturbed["sha256"] != before["sha256"]
            assert call("savestate.load", path=str(saved))["state"] == "frozen"
            if run == 1 and read_all:
                assert memory(call) == memory_before
        policy = {"percent": percent} if percent else {"unlimited": True}
        assert call("emucap.pacing", **policy)["percent"] == percent
        sequence = [sample()]
        if temporal:
            assert sequence[0]["presentation"] == info["presentation"]
        for _ in range(6):
            step(call, 1)
            sequence.append(sample())
        assert len({s["sha256"] for s in sequence}) == 7
        if temporal:
            assert len({s["presentation"]["output"] for s in sequence}) == 7
        if rows:
            for i, (expected, got) in enumerate(zip(rows[0]["sequence"], sequence)):
                assert got == expected, (percent, i, expected, got)
        rows.append({"percent": percent, "sequence": sequence})
        print("matched", run, percent or "unlimited", "images", len(sequence), flush=True)

    rejected = check_rejections(call, out, original) if negatives else []
    return {"runs": rows, "snapshot": info, "memory": memory_before, "rejected": rejected}


def check_self_texture(call, out):
    """Read the cached target, invalidate it with guest TEXFLUSH, then read B."""
    assert call("emucap.pacing", unlimited=True)["percent"] == 0
    step(call, 3)
    markers = struct.unpack("<3I", read_memory(call, 0x041A0600, 12))
    assert 0x08000000 <= markers[0] < markers[1] < markers[2] < 0x0c000000
    a, b = bytes([204, 0, 17]), bytes([0, 187, 34])
    assert screenshot(call).tobytes() == a * (480 * 272)
    solid_a = digest((a + b"\xff") * (480 * 272))
    solid_b = digest((b + b"\xff") * (480 * 272))
    assert solid_a != solid_b
    rows = []
    origin = out / "origin.ppst"
    for run in range(3):
        sequence = []
        for i, pc in enumerate(markers):
            if run and not i:
                assert call("savestate.load", path=str(origin))["state"] == "frozen"
            else:
                receipt = call("cpu.runUntil", address=pc)
                assert receipt["reason"] == "cpu.breakpoint" and receipt["pc"] == pc
            halt = halted(call)
            assert halt["pc"] == pc
            shot = screenshot(call)
            # B fills the live target. A cached bind must restore the left
            # half from A. After TEXFLUSH the right half of B fills it again.
            row = (a if i == 1 else b) * 240 + b * 240
            assert shot.size == (480, 272) and shot.tobytes() == row * 272, (run, i, shot.getcolors())
            saved = origin if not run and not i else out / "probe.ppst"
            call("savestate.save", path=str(saved))
            assert halted(call) == halt
            state, _ = parse_state(saved)
            if i < 2:
                copy = state["copy"]
                assert copy and state["planes"][copy]["color"] == solid_a
                if not i:
                    assert state["planes"][1]["color"] == solid_b
            sequence.append(halt | {"sha256": digest(shot.tobytes()), "planes": state["planes"],
                                    "copy": state["copy"]})
            if not run and not i:
                info = state
        if rows:
            assert sequence == rows[0]
        rows.append(sequence)
        print("matched cached A, changed B and guest TEXFLUSH", run, flush=True)
    return {"runs": rows, "snapshot": info}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("backend", choices=("gles", "vulkan", "d3d11"))
    parser.add_argument("--gui", action="store_true")
    parser.add_argument("--no-vsync", action="store_true", help="disable host VSync in the isolated GUI profile")
    parser.add_argument("--temporal", action="store_true")
    parser.add_argument("--negative", action="store_true")
    parser.add_argument("--memory", action="store_true")
    parser.add_argument("--self-texture", action="store_true", help="use the matching self-texture PRX")
    args = parser.parse_args()
    if (args.temporal or args.no_vsync) and not args.gui:
        parser.error("temporal history and VSync settings require the SDL GUI")
    if args.self_texture and (args.temporal or args.negative or args.memory):
        parser.error("use --self-texture separately from the depth fixture checks")
    if not __debug__:
        parser.error("run without Python optimization")
    binary, rom, out = (v.resolve() for v in (args.binary, args.fixture, args.output))
    mode = rom.parent.stat().st_mode
    with native(binary, rom, out, args.backend, gui=args.gui,
                temporal=args.temporal, no_vsync=args.no_vsync) as call:
        if args.self_texture:
            report = check_self_texture(call, out)
        else:
            report = check_ordered(call, out, args.temporal, args.negative, args.memory)
    assert mode == rom.parent.stat().st_mode
    assert report["snapshot"]["backend"] == {"gles": 0, "vulkan": 4, "d3d11": 3}[args.backend]
    report.update(binary_sha256=digest(binary.read_bytes()), fixture_sha256=digest(rom.read_bytes()),
                  backend=args.backend, gui=args.gui, no_vsync=args.no_vsync,
                  temporal=args.temporal, self_texture=args.self_texture)
    (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
