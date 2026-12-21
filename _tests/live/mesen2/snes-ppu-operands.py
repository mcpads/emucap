#!/usr/bin/env python3
"""Compare SNES immediate LDA rows with independent instruction and PRG reads.

Choose frames in which every immediate LDA, including its opcode and all
operands, is serviced by the cartridge within that frame. The following
instruction must also start there so its accumulator can be checked. A
partial instruction or execution from RAM is outside this probe's scope.
"""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import runpy

from recording_archive import digest
from support import ROOT

cpu = runpy.run_path(str(Path(__file__).with_name("snes-ppu-nmi.py")))
projection = cpu["projection"]
ROW = cpu["capture"]["ROW"]


def frame_rows(root, selected):
    for bundle, scope, _ in projection["members"](root):
        if not any(scope["f_start"] <= f < scope["f_end"] for f in selected):
            continue
        for frame, opening, fence, raw in projection["frames"](bundle, projection["IMMEDIATE"]):
            if frame in selected:
                yield frame, opening["cpu"], fence["rows_sha256"], raw


def verify(frame, opened, raw, rom, instructions, reads):
    """Check each dispatch and service clock. A final prefetch can straddle a frame fence."""
    actual = []
    for tick, dispatch, packed, offset, pc, value, kind, op in ROW.iter_unpack(raw):
        if op == 0xA9 and kind in (1, 2, 3):
            assert kind == 1, "select a frame with cartridge operands only"
            actual.append((tick, dispatch, packed & 0xFFFFFF, offset, pc, value, packed >> 24))
    assert actual, f"no immediate LDA operands in frame {frame}"
    fetches = defaultdict(list)
    for count, event in reads:
        payload = event["payload"]
        if payload["operation"] in (2, 3):
            assert event["frame"] == frame
            fetches[count - 1].append((event["clock"]["tick"], payload))
    expected, widths = [], Counter()
    for i, ins in enumerate(instructions):
        state = ins["payload"]
        if state["opcode"] != 0xA9:
            continue
        assert ins["frame"] == frame and i + 1 < len(instructions), "incomplete LDA at frame end"
        nxt = instructions[i + 1]
        assert nxt["frame"] == frame
        width = 1 if state["ps"] & 0x20 else 2
        widths[width] += 1
        services = fetches[i]
        assert len(services) == width + 1, "expected a cartridge opcode and all operand bytes"
        pc, loaded, prior = state["pc"], 0, ins["clock"]["tick"]
        for j, (tick, data) in enumerate(services):
            assert prior < tick <= nxt["clock"]["tick"]
            prior = tick
            bus = (pc & 0xFF0000) | ((pc + j) & 0xFFFF)
            assert data["bus_address"] == data["pc"] == bus
            offset, value = data["content_offset"], data["value"]
            assert 0 <= offset < len(rom) and rom[offset] == value
            if j == 0:
                assert data["operation"] == 2 and value == 0xA9
                continue
            assert data["operation"] == 3
            loaded |= value << (8 * (j - 1))
            expected.append((tick, opened + i + 1, bus, offset, pc, value, 1 if width == 1 else j + 1))
        # A narrow LDA leaves the high byte untouched.
        assert nxt["payload"]["a"] == (loaded | (state["a"] & 0xFF00 if width == 1 else 0))
    assert len(actual) == len(expected), (frame, len(actual), len(expected))
    for row, callback in zip(actual, expected, strict=True):
        assert row == callback, (frame, row, callback)
    return dict(frame=frame, narrow=widths[1], wide=widths[2], operand_bytes=len(actual))


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    for key in ("rom", "immediate", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--frame", type=int, required=True, action="append")
    args = parser.parse_args()
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    selected = set(args.frame)
    root = args.immediate
    if len(selected) != len(args.frame):
        parser.error("specify each frame once")
    movie = (root / "input.movie").read_bytes().splitlines(True)
    if not all(1 <= f <= len(movie) for f in selected):
        parser.error("selected frame outside the campaign")
    args.output.mkdir(mode=0o700, parents=True)
    cli, control = args.bin / "emucap", args.bin / "emucap-mcp"
    inputs = {
        str(p): digest(p) for p in (args.rom, cli, control, root / "input.movie", root / "campaign.jsonl")
    }
    cpu["write_json"](args.output / "inputs.json", inputs)
    report = projection["replay"](cli, root, args.rom, projection["IMMEDIATE"], "--examples", "0")
    assert report["media_sha256"] == inputs[str(args.rom)] and report["f_end"] == len(movie) + 1
    assert report["input_movie_sha256"] == inputs[str(root / "input.movie")]
    rom = args.rom.read_bytes()
    seen = {report["launch_id"]}
    results = []
    for frame, opened, pin, rows in frame_rows(root, selected):
        launch, manifest, ins, events = cpu["collect"](
            args, args.output / f"cpu-{frame}", report, movie, frame, frame + 1, extra="snes_content_read"
        )
        assert launch not in seen
        seen.add(launch)
        result = verify(frame, opened, rows, rom, ins, events[frame])
        results.append(dict(result, rows_sha256=pin, witness=manifest))
        print(json.dumps(result), flush=True)
    assert [r["frame"] for r in results] == sorted(selected)
    assert all(digest(Path(p)) == expected for p, expected in inputs.items())
    cpu["write_json"](
        args.output / "passed.json",
        dict(
            manifest_chain_sha256=report["manifest_chain_sha256"],
            native_rows_sha256=report["native_rows_sha256"],
            launches=len(seen),
            cases=results,
        ),
    )


if __name__ == "__main__":
    main()
