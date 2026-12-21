#!/usr/bin/env python3
"""Record native rows from cold startup, verifying the PC-98 reset port transition."""

import argparse
import ctypes as C
import hashlib
import importlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from libretro_fixture import open_game

REPO = Path(__file__).resolve().parents[3]
timer_campaign = importlib.import_module("timer_campaign")


def capture(core, frames, action, work, stream=None):
    if stream:
        stream.write(b"NP2RST01")

    disk, firmware, _ = timer_campaign.image(work, REPO)
    system = work / "system"
    system.mkdir()
    firmware.rename(system / "np2kai")
    so, callbacks, video = open_game(core, system, work, disk, fixed_rtc=True)
    opening = (C.c_uint64 * 4)()
    closing = (C.c_uint64 * 5)()
    edge = (C.c_uint64 * 14)()
    block = (C.c_ubyte * (200 * 256))()
    events = []
    previous = None
    digest = hashlib.sha256()
    empty = 0
    so.retro_run()
    assert not video
    for frame in range(frames):
        if frame == 0:
            assert so.emucap_np2_record_launch(400000, opening, 4) == 1
        else:
            assert so.emucap_np2_record_start(frame, 400000, opening, 4) == 1
        assert opening[0] == frame and (previous is None or list(opening) == previous)
        if action != "legacy":
            assert so.emucap_np2_record_enable_reset_edge() == 1
        if action == "external" and frame == 1:
            so.retro_reset()
        so.retro_run()
        finish = so.emucap_np2_record_finish(closing, 5)
        if (action == "legacy" and frame == 493) or (
            action == "external" and frame == 1
        ):
            assert finish == -2 and so.emucap_np2_record_reset_edge(edge, 14) == -2
            return {"refused_frame": frame, "action": action}
        assert finish == 1, (frame, finish)
        assert closing[0] == frame + 1 and closing[2] == opening[2] + closing[4]
        has_edge = (
            so.emucap_np2_record_reset_edge(edge, 14) if action != "legacy" else 0
        )
        assert has_edge in (0, 1)
        if has_edge:
            assert (edge[0], edge[2], edge[4], edge[5]) == (
                frame,
                opening[1],
                closing[1],
                0,
            )
            assert (
                edge[4] == edge[2] + 1 and opening[2] <= edge[9] < edge[1] < closing[2]
            )
            assert opening[3] <= edge[11] <= edge[3] and edge[12] == 0xF0
            events.append({"edge": list(edge)})
        else:
            assert opening[1] == closing[1]
        tick = opening[3]
        digest.update(struct.pack("<4Q", *opening))
        if has_edge:
            digest.update(struct.pack("<14Q", *edge))
        if stream:
            stream.write(struct.pack("<10Q", *opening, *closing, has_edge))
            if has_edge:
                stream.write(struct.pack("<14Q", *edge))
        for offset in range(0, closing[4], 256):
            n = min(256, closing[4] - offset)
            assert so.emucap_np2_record_part(offset, n, block, n * 200) == n
            data = bytes(memoryview(block).cast("B")[: n * 200])
            digest.update(data)
            if stream:
                stream.write(data)
            for i, (ordinal, row_tick) in enumerate(
                struct.iter_unpack("<QQ184x", data)
            ):
                assert ordinal == opening[2] + offset + i
                if has_edge and ordinal in (edge[9], edge[1]):
                    row = struct.unpack_from("<QQ40I24s", data, i * 200)
                    instr = row[-1][: row[36]].hex()
                    if ordinal == edge[9]:
                        assert row[3] == edge[10] and row_tick <= edge[11]
                        events[-1]["port_instruction"] = instr
                    else:
                        assert tick <= edge[3]
                        tick = edge[5]
                        assert (row[17], row[23], row[2]) == tuple(edge[6:9])
                        events[-1]["after_reset"] = [row[3], instr, row_tick]
                assert row_tick >= tick
                tick = row_tick
        assert tick <= closing[3]
        previous = list(closing)[:4]
        digest.update(struct.pack("<5Q", *closing))
        empty += int(closing[4] == 0)
        assert so.emucap_np2_record_clear() == 1
    assert len(events) == int(frames >= 494)
    ram = (C.c_ubyte * 6)()
    assert so.emucap_np2_peek_memory(0x5000, ram, 6) == 1
    if frames >= 500:
        assert ram[0:2] == ram[2:4] and bytes(ram[4:]) == bytes.fromhex("a598")
    so.retro_unload_game()
    so.retro_deinit()
    return dict(
        frames=frames,
        closing=previous,
        empty=empty,
        sha256=digest.hexdigest(),
        events=events,
        ram=bytes(ram).hex(),
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--core", type=Path, required=True)
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument(
        "--action", choices=["capture", "external", "legacy"], default="capture"
    )
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--cli", type=Path, help="stream all rows to the independent Rust verifier"
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="np2-reset-edge-") as tmp:
        if args.cli:
            assert args.action == "capture"
            with (Path(tmp) / "receipt.json").open("w+") as out:
                with subprocess.Popen(
                    [
                        args.cli,
                        "verify-np2kai-reset-stream",
                        "--frames",
                        str(args.frames),
                    ],
                    stdin=subprocess.PIPE,
                    stdout=out,
                ) as verify:
                    try:
                        result = capture(
                            args.core, args.frames, args.action, Path(tmp), verify.stdin
                        )
                    finally:
                        verify.stdin.close()
                    assert verify.wait() == 0
                out.seek(0)
                result["receipt"] = json.load(out)
        else:
            result = capture(args.core, args.frames, args.action, Path(tmp))
    args.output.write_text(json.dumps(result, indent=2) + "\n")
