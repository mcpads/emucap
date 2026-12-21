#!/usr/bin/env python3
"""Check pre-write renderer bytes against a strictly earlier, idle PPU snapshot.

Requires a reset-release campaign whose first window ends before the first
physical commit or renderer use. A snapshot alone cannot identify the writer.
For power-on and all pixel profiles independently reproduce the memory fills
using Python's MT engine. Display campaigns require a first snapshot before
any OAM commits. In pixel captures count winning selections that refer to
the initial VRAM or CGRAM bytes. Report which frames used untouched bytes and
how long the bytes remained unwritten. With --indexed-base, compare every native
row, previous fence field and terminal member to an earlier indexed campaign.
"""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
import random
from pathlib import Path
import runpy
import struct
import zlib

from recording_archive import digest
from snes_ppu_pixels import last_fence
from support import ROOT

projection = runpy.run_path(str(Path(__file__).with_name("snes-ppu-projection.py")))
ROW = struct.Struct("<QQIIIHBB")
READERS = ("bg_chr", "obj_chr", "bg_map", "palette", "mode7_map", "mode7_chr", "bg_h_offset", "bg_v_offset")


def regenerate(rom, info, snapshots, oam=None):
    # The single-integer seed constructor in C++ differs from random.seed.
    # Set the initial state explicitly and let Python perform every twist and draw.
    state = [1162696003]
    for i in range(1, 624):
        prev = state[-1]
        state.append((1812433253 * (prev ^ (prev >> 30)) + i) & 0xFFFFFFFF)
    rng = random.Random(0)
    rng.setstate((3, (*state, 624), None))
    shift = min(rom.read_bytes()[info["sram_header"] + 0x28] & 15, 8)
    size = 1024 << shift if shift else 0
    assert size == info["sram_size"]
    start = (size + 65536 + 128 + 131072) // 4
    for _ in range(start):
        rng.getrandbits(32)
    pairs = [(rng.getrandbits(32), rng.getrandbits(32)) for _ in range((65536 + 512) // 8)]
    matches = []
    for half in ("low", "high"):
        data = b"".join(struct.pack("<II", *(p if half == "low" else p[::-1])) for p in pairs)
        video, raw = data[:65536], data[65536:]
        palette = bytes(v & (127 if i % 2 else 255) for i, v in enumerate(raw))
        if video == snapshots["vram"] and palette == snapshots["cgram"]:
            matches.append(
                dict(
                    first_draw_half=half,
                    power_seed=state[0],
                    power_draw_start=start,
                    power_draw_vram_end=start + len(video) // 4,
                    power_draw_cgram_end=start + len(data) // 4,
                    power_vram_sha256=hashlib.sha256(video).hexdigest(),
                    power_cgram_raw_sha256=hashlib.sha256(raw).hexdigest(),
                    power_cgram_sha256=hashlib.sha256(palette).hexdigest(),
                )
            )
    (fills,) = matches
    if oam is not None:
        # Use the word order inferred from VRAM and CGRAM without trying
        # both orders again for the next 136 draws.
        pairs = [(rng.getrandbits(32), rng.getrandbits(32)) for _ in range(544 // 8)]
        high = fills["first_draw_half"] == "high"
        assert oam == b"".join(struct.pack("<II", *(p[::-1] if high else p)) for p in pairs)
    return fills


def checked_frames(root, block, report, fills, indexed):
    windows = projection["members"](root)
    previous = projection["members"](indexed) if indexed else None
    frames = projection["frames"]
    seen = 0
    stable = {k: v for k, v in fills.items() if k.startswith("power_")}
    for bundle, scope, fixed in windows:
        history = None
        if previous is not None:
            peer, old_scope, old_fixed = next(previous)
            if block in projection["WRITERS"]:
                del fixed["snapshots/oam.bin"]
            assert (scope, fixed) == (old_scope, old_fixed), "different scope, input, state or memory"
            history = frames(peer, projection["INDEXED_ALU"], keep_sram=True, keep_alu=True)
        for frame, opening, end, raw, pixels in projection["frame_data"](
            bundle, block, keep_sram=True, keep_alu=True, keep_pixels=block in projection["OUTPUTS"]
        ):
            assert frame == report["f_start"] + seen
            seen += 1
            if fills:
                for fence in (opening, end):
                    assert fence["epoch"] == 2 and fence["host_write_generation"] == 0
                    actual = {k: v for k, v in fence.items() if k.startswith("power_")}
                    assert actual == dict(
                        stable, power_resets=1, power_host_writes=0, power_commits=fence["commits"]
                    )
            if history is not None:
                old_frame, before, after, rows = next(history)
                assert old_frame == frame and rows == raw, ("native rows differ", frame)
                for a, b in ((before, opening), (after, end)):
                    assert a == {k: v for k, v in b.items() if not k.startswith("power_")}, frame
            yield frame, end, raw, pixels
        assert history is None or next(history, None) is None
    assert previous is None or next(previous, None) is None
    assert seen == report["f_end"] - report["f_start"]


def count_selections(packed, initial_rows, counts):
    """Join each screen's six references to this frame's pre-write physical reads."""
    pair = struct.Struct("<6I8x6I24x")
    stream = zlib.decompressobj()
    raw = stream.decompress(packed, 239 * 256 * pair.size + 1)
    assert stream.eof and not stream.unused_data and not stream.unconsumed_tail
    assert len(raw) in (224 * 256 * pair.size, 239 * 256 * pair.size)
    for refs in pair.iter_unpack(raw):
        counts["main"] += not initial_rows.isdisjoint(refs[:6])
        counts["sub"] += not initial_rows.isdisjoint(refs[6:])


def lifetime(initial_frames, rendered, first_write, uses, snapshots):
    """Separate the end of renderer use from the first commit to a sampled byte."""
    ranges = []
    for frame in sorted(initial_frames):
        if ranges and ranges[-1][1] == frame:
            ranges[-1][1] += 1
        else:
            ranges.append([frame, frame + 1])
    last = max(initial_frames, default=None)
    result = dict(
        frames_with_initial_reads=len(initial_frames),
        frame_ranges_exclusive_end=ranges,
        next_renderer_frame=next((f for f in rendered if last is not None and f > last), None),
    )
    for memory, written in first_write.items():
        remaining = sorted(addr for addr in uses[memory] if written[addr] is None)
        later = sum(written[addr] is not None and written[addr] > last for addr in uses[memory])
        result[memory] = dict(
            sampled_unwritten_at_last_use=len(remaining) + later,
            unwritten_at_end=written.count(None),
            sampled_unwritten_at_end=len(remaining),
            sampled_unwritten_examples=[
                dict(offset=addr, value=snapshots[memory][addr], byte_uses=uses[memory][addr])
                for addr in remaining[:8]
            ],
        )
    return result


def check(root, rom, cli, indexed=None):
    block = projection["read"](root / "inputs.json")["block"]
    report = projection["replay"](cli, root, rom, block)
    assert report["opening"]["commits"] == report["opening"]["samples"] == 0
    power = block == projection["POWER"] or block in projection["OUTPUTS"]
    first, scope, fixed = next(projection["members"](root))
    extra = {}
    if indexed:
        assert power, "--indexed-base requires a power-on campaign"
        base = projection["replay"](cli, indexed, rom, projection["INDEXED_ALU"])
        assert base["launch_id"] != report["launch_id"]
        for field in (
            "opening",
            "closing",
            "windows",
            "f_start",
            "f_end",
            "input_movie_sha256",
            "media_sha256",
            "renderer_reads",
            "native_rows",
            "native_rows_sha256",
        ):
            assert base[field] == report[field], field
        assert base["result"]["interval"] == {
            k: v for k, v in report["result"]["interval"].items() if k != "power_on"
        }
        assert "selected_power_on_reads" not in base["result"]
        extra["indexed_base"] = dict(
            manifest_chain_sha256=base["manifest_chain_sha256"],
            native_rows=base["native_rows"],
            native_rows_sha256=base["native_rows_sha256"],
            windows=base["windows"],
        )
    snapshots, first_write, pins = {}, {}, {}
    for memory, size in (("vram", 65536), ("cgram", 512)):
        rel = f"snapshots/{memory}.bin"
        pins[memory] = digest(first / rel)
        assert pins[memory] == fixed[rel]
        snapshots[memory] = (first / rel).read_bytes()
        assert len(snapshots[memory]) == size
        first_write[memory] = [None] * size
    fills = {}
    if power:
        oam = None
        if block in projection["WRITERS"]:
            fence = last_fence(first)
            assert fence["oam_commits"] == 0, "need a snapshot before any OAM commits"
            assert fence["power_draw_oam_end"] == fence["power_draw_cgram_end"] + 544 // 4
            rel = "snapshots/oam.bin"
            oam = (first / rel).read_bytes()
            pin = report["result"]["pixels"]["display_writers"]["power_oam_sha256"]
            assert hashlib.sha256(oam).hexdigest() == fixed[rel] == pin == fence["oam_sha256"]
            extra["power_oam_sha256"] = pin
            extra["power_draw_oam_end"] = fence["power_draw_oam_end"]
        fills = regenerate(rom, report["result"]["interval"]["sram_map"], snapshots, oam)
        assert fills == report["result"]["interval"]["power_on"]
        extra["power_on"] = fills
    totals = defaultdict(Counter)
    values = defaultdict(Counter)
    distinct = defaultdict(set)
    first_use, last_use = {}, {}
    initial_frames, rendered = set(), []
    uses = {"vram": Counter(), "cgram": Counter()}
    samples, commits = 0, 0
    selections = dict(main=0, sub=0)
    for frame, end, raw, pixels in checked_frames(root, block, report, fills, indexed):
        if frame < scope["f_end"]:
            assert end["commits"] == end["samples"] == 0, "need an earlier idle PPU snapshot"
            continue
        if end["samples"] > samples:
            rendered.append(frame)
        initial_rows = set()
        for row, (_, _, _, offset, count, word, kind, _) in enumerate(ROW.iter_unpack(raw), 1):
            if kind == 5:
                if first_write["vram"][offset] is None:
                    first_write["vram"][offset] = frame
                commits += 1
            elif kind == 7:
                if first_write["cgram"][offset] is None:
                    first_write["cgram"][offset : offset + 2] = [frame, frame]
                commits += 1
            elif 8 <= kind <= 15:
                samples += count
                reader = READERS[kind - 8]
                memory = "cgram" if kind == 11 else "vram"
                width = 1 if kind in (12, 13) else 2
                initial = 0
                for lane in range(width):
                    address = offset + lane
                    if first_write[memory][address] is not None:
                        continue
                    byte = (word >> (8 * lane)) & 255
                    assert snapshots[memory][address] == byte, (frame, reader, address)
                    values[reader][byte] += count
                    distinct[reader].add(address)
                    uses[memory][address] += count
                    initial += 1
                if initial:
                    if pixels:
                        initial_rows.add(row)
                    initial_frames.add(frame)
                    first_use.setdefault(reader, frame)
                    last_use[reader] = frame
                    totals[reader]["byte_reads"] += count * initial
                    totals[reader]["reads"] += count
                    totals[reader]["mixed_reads"] += count * (initial < width)
        assert end["samples"] == samples and end["commits"] == commits
        if initial_rows:
            count_selections(pixels, initial_rows, selections)
    assert samples == report["renderer_reads"]
    if block in projection["OUTPUTS"]:
        before = report["result"]["pixels"]["selected"]["before_math"]
        for screen, count in selections.items():
            assert count == before[screen + "_with_origin"]["power_on"]
        extra["power_on_selections_before_math"] = selections
    for key, stats in report["result"]["readers"].items():
        expected = stats["unresolved_byte_reads"].get("ppu_before_window", 0)
        if power:
            assert not expected
            expected = stats["power_on_byte_reads"]
            assert stats["power_on"] == totals[key]["reads"] - totals[key]["mixed_reads"]
        if indexed:
            old = base["result"]["readers"][key]
            assert old["unresolved_byte_reads"].get("ppu_before_window", 0) == expected
            for name in (
                "reads",
                "reads_from_stz",
                "computed",
                "rom_reads_via_sram",
                "reads_from_prg_operands",
            ):
                assert old[name] == stats[name], (key, name)
        assert totals[key]["byte_reads"] == expected, (key, expected, totals[key])
    checked = dict(
        reads=sum(v["reads"] for v in totals.values()),
        whole_reads=sum(v["reads"] - v["mixed_reads"] for v in totals.values()),
        byte_reads=sum(v["byte_reads"] for v in totals.values()),
    )
    assert checked == report["prior_snapshot_ppu"]
    if power:
        assert checked["whole_reads"] == report["result"]["selected_power_on_reads"]
        assert sum(sum(counter.values()) for counter in uses.values()) == checked["byte_reads"]
        extra["distinct_initial_bytes"] = {memory: len(counter) for memory, counter in uses.items()}
        extra["initial_lifetime"] = lifetime(initial_frames, rendered, first_write, uses, snapshots)
    return dict(
        **extra,
        manifest_chain_sha256=report["manifest_chain_sha256"],
        input_movie_sha256=report["input_movie_sha256"],
        media_sha256=report["media_sha256"],
        snapshot_after_frame=scope["f_end"] - 1,
        snapshot_sha256=pins,
        renderer_reads=samples,
        prior_snapshot_ppu=checked,
        readers={
            k: dict(
                **totals[k],
                distinct_bytes=len(distinct[k]),
                byte_histogram=values[k],
                first_frame=first_use[k],
                last_frame=last_use[k],
            )
            for k in sorted(first_use)
        },
    )


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--campaign", type=Path, required=True)
    parser.add_argument(
        "--indexed-base", type=Path, help="same movie and partitions on the indexed ALU profile"
    )
    parser.add_argument("--rom", type=Path, required=True)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    report = check(args.campaign, args.rom, args.cli, args.indexed_base)
    with args.output.open("x") as out:
        json.dump(report, out, indent=2)
        out.write("\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
