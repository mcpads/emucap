#!/usr/bin/env python3
"""Check the native projection of a pair of reset-to-render campaigns.

Use the same movie and window size in independent launches. Project an
extended recording onto a basic one, or compare --index-steps against
--stack-base, --immediate against --index-base, --sram against
--immediate-base, or --alu / --indexed-alu against --sram-base.
An --alu-base checks only the additions in --indexed-alu. The CLI replays
both campaigns. The builds may differ. For --power-base and --pixels, or
--pixel-base / --display-base and --display-writers, or --display-base
and --fields on progressive input, partitions can differ.
Every native row, shared output stream and common halt must agree.
"""

import argparse
from bisect import bisect_left
from collections import Counter
import hashlib
import json
from pathlib import Path
import struct
import subprocess

from recording_archive import digest
from snes_display_writers import TransferSources
import snes_ppu_fields as fields
from support import ROOT

BASIC = "snes_ppu_lineage_block"
CPU = "snes_ppu_lineage_cpu_block"
STACK = "snes_ppu_lineage_stack_block"
INDEX = "snes_ppu_lineage_index_block"
IMMEDIATE = "snes_ppu_lineage_immediate_block"
FENCE = "snes_ppu_lineage_fence"
SRAM = "snes_ppu_lineage_sram_block"
SRAM_FENCE = "snes_ppu_lineage_sram_fence"
ALU = "snes_ppu_lineage_alu_block"
INDEXED_ALU = "snes_ppu_lineage_indexed_alu_block"
ALU_FENCE = "snes_ppu_lineage_alu_fence"
POWER = "snes_ppu_lineage_power_block"
POWER_FENCE = "snes_ppu_lineage_power_fence"
PIXEL = "snes_ppu_lineage_pixel_block"
PIXEL_FENCE = "snes_ppu_lineage_pixel_fence"
DISPLAY = "snes_ppu_lineage_display_block"
DISPLAY_FENCE = "snes_ppu_lineage_display_fence"
OUTPUTS = {
    PIXEL: "snes_ppu_output_block",
    DISPLAY: "snes_ppu_display_output_block",
    fields.BLOCK: fields.OUTPUT,
}
WRITERS = (DISPLAY, fields.BLOCK)
DISPLAY_FIELDS = {
    "display_bytes",
    "display_links",
    "display_rows",
    "display_sha256",
    "display_startup_rows",
    "display_writes",
    "oam_commits",
    "oam_sha256",
    "power_draw_oam_end",
}
OUTPUT_FIELDS = {
    "output_frame",
    "output_width",
    "output_overscan",
    "pixel_bytes",
    "pixels_sha256",
    "output_sha256",
}
FENCES = {
    SRAM: SRAM_FENCE,
    ALU: ALU_FENCE,
    INDEXED_ALU: ALU_FENCE,
    POWER: POWER_FENCE,
    PIXEL: PIXEL_FENCE,
    DISPLAY: DISPLAY_FENCE,
    fields.BLOCK: fields.FENCE,
}
ALU_FIELDS = ("alu_begins", "alu_ends", "alu_reads")
SRAM_FIELDS = {"sram_header", "sram_size", "sram_pages_sha256", "sram_reads", "sram_writes"}


def read(path):
    return json.loads(path.read_bytes())


def replay(cli, root, rom, block, *options):
    index = root / "campaign.jsonl"
    result = read(root / "passed.json")
    assert digest(index) == result["index_sha256"]
    movie = digest(root / "input.movie")
    data = subprocess.check_output(
        [cli, "lookup-snes-ppu-lineage-campaign", index, "--rom", rom, "--movie-sha256", movie, *options]
    )
    x = json.loads(data)
    assert x["manifest_chain_sha256"] == result["manifest_chain_sha256"]
    assert x["event_block"] == block and x["origin"] == "reset_release" and x["opening"]["ordinal"] == 0
    size = x["result"]["interval"]["sram_map"]["sram_size"] if block in FENCES else 0
    assert (
        x["checked_snapshot_members"] == (3 + (block in WRITERS) + (size + 131071) // 131072) * x["windows"]
    )
    assert x["native_rows_sha256"] == read(root / "full.json")["native_rows_sha256"]
    return x


def members(root, *, extra_sram=False):
    with (root / "campaign.jsonl").open("rb") as lines:
        next(lines)
        for line in lines:
            ref = json.loads(line)
            bundle = root / ref["bundle_path"]
            assert digest(bundle / "manifest.json") == ref["manifest_sha256"]
            manifest = read(bundle / "manifest.json")
            fixed = {m["path"]: m["sha256"] for m in manifest["members"] if m["role"] != "events"}
            if extra_sram:
                for snapshot in manifest["request"]["terminal_snapshots"]:
                    if snapshot["memory_type"] == "snesSaveRam":
                        del fixed["snapshots/" + snapshot["label"] + ".bin"]
            yield bundle, manifest["scope"], fixed


def frames(bundle, block, *, keep_sram=False, keep_alu=False):
    for frame, start, end, rows, _ in frame_data(bundle, block, keep_sram=keep_sram, keep_alu=keep_alu):
        yield frame, start, end, rows


def frame_data(bundle, block, *, keep_sram=False, keep_alu=False, keep_pixels=False, project_to=None):
    start, rows = None, bytearray()
    pixels = bytearray()
    with (bundle / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            e = json.loads(line)
            p = e["payload"]
            if e["class"] == FENCES.get(block, FENCE):
                if block in OUTPUTS:
                    if keep_pixels and p["closing"]:
                        n = p["pixel_bytes"]
                        assert n and len(pixels) == n + p.get("display_bytes", 0)
                        assert hashlib.sha256(pixels[:n]).hexdigest() == p["pixels_sha256"]
                        if block in WRITERS:
                            assert hashlib.sha256(pixels[n:]).hexdigest() == p["display_sha256"]
                            if project_to not in WRITERS:
                                del pixels[n:]
                    if block == fields.BLOCK and project_to != fields.BLOCK:
                        for key in fields.LATCH:
                            del p[key]
                    if block in WRITERS and project_to not in WRITERS:
                        for key in DISPLAY_FIELDS:
                            del p[key]
                    if project_to not in OUTPUTS:
                        for key in OUTPUT_FIELDS:
                            del p[key]
                if block in (ALU, INDEXED_ALU, POWER, PIXEL, *WRITERS) and not keep_alu:
                    for key in ALU_FIELDS:
                        del p[key]
                if block in FENCES and not keep_sram:
                    for key in SRAM_FIELDS:
                        del p[key]
                if p["closing"]:
                    assert start is not None
                    assert hashlib.sha256(rows).hexdigest() == p["rows_sha256"]
                    yield e["frame"], start, p, rows, pixels
                    start = None
                else:
                    assert start is None
                    start, rows, pixels = p, bytearray(), bytearray()
            elif e["class"] == block:
                assert start is not None
                rows.extend(bytes.fromhex(p["data"]))
            elif keep_pixels and e["class"] == OUTPUTS[block]:
                assert start is not None and p["offset"] == len(pixels)
                pixels.extend(bytes.fromhex(p["data"]))
    assert start is None


class ArithmeticProjection:
    """A commit can follow its last DMA source across a frame or window seam."""

    def __init__(self, old_block):
        self.keep_alu = old_block == ALU
        self.source = None
        self.removed = 0
        self.counts = Counter()
        self.opcodes = Counter()

    def fence(self, opening):
        # Compare the actual per-frame native counters, including the ones
        # introduced by the earlier arithmetic profile.
        copy = dict(opening, ordinal=opening["ordinal"] - self.removed)
        for key in ALU_FIELDS:
            copy[key] -= self.counts[key]
            if not self.keep_alu:
                assert copy.pop(key) == 0
        return copy

    def project(self, rows, start):
        kept = bytearray()
        begin = 0
        for i in range(0, len(rows), 32):
            kind = rows[i + 30]
            if 19 <= kind <= 24:
                if self.keep_alu and rows[i + 31] not in (0x1D, 0x3E, 0xDE, 0xFE, 0x80):
                    continue
                self.removed += 1
                self.counts[ALU_FIELDS[min(kind - 19, 2)]] += 1
                if kind == 20:
                    self.opcodes[hex(rows[i + 31])] += 1
                kept.extend(rows[begin:i])
                begin = i + 32
            elif rows[i + 19] >= 128:
                if kind in (1, 2, 3, 17):
                    self.source = (start + i // 32 + 1, self.removed)
                elif 4 <= kind <= 7:
                    ref = struct.unpack_from("<I", rows, i + 24)[0]
                    if ref:
                        assert self.source and self.source[0] == ref
                        struct.pack_into("<I", rows, i + 24, ref - self.source[1])
                        self.source = None
        kept.extend(rows[begin:])
        return kept


def project(rows, start, removed, opcodes, stack_bytes, base_rows=None, operands=None, sram=None):
    """Remove only new evidence and rebase forward DMA references."""
    kept = bytearray()
    begin = 0
    for i in range(0, len(rows), 32):
        kind = rows[i + 30]
        actor = rows[i + 19]
        opcode = rows[i + 31]
        if sram is not None and kind in (16, 17, 18):
            # Every marker already existed. Reads were Other with no physical
            # offset. Only committed save RAM writes add new ordinals.
            if kind == 16:
                continue
            sram["offsets"].add(struct.unpack_from("<I", rows, i + 20)[0])
            if kind == 17:
                sram["reads"] += 1
                rows[i + 30] = 3
                struct.pack_into("<I", rows, i + 20, 0xFFFFFFFF)
            else:
                sram["writes"] += 1
                removed.append(start + i // 32 + 1)
                kept.extend(rows[begin:i])
                begin = i + 32
            continue
        if base_rows is not None and kind == 16:
            # Keep every old marker byte for byte. Index steps can extend
            # the observed run to an existing instruction such as PLB.
            j = len(kept) + i - begin
            if rows[i : i + 32] == base_rows[j : j + 32]:
                continue
        cpu_source = 1 <= kind <= 3 and actor in (1, 2, 3)
        literal = operands is not None and cpu_source and opcode == 0xA9
        if kind == 16 or literal or (base_rows is None and cpu_source and opcode == 0x68):
            if kind == 16:
                opcodes[hex(opcode)] += 1
            elif literal:
                operands[{1: "rom", 2: "wram", 3: "other"}[kind]] += 1
            else:
                stack_bytes["pull"] += 1
            removed.append(start + i // 32 + 1)
            kept.extend(rows[begin:i])
            begin = i + 32
        elif base_rows is None and 4 <= kind <= 7 and actor in (1, 2, 3) and opcode == 0x48:
            stack_bytes["push"] += 1
            rows[i + 19] = 0
        elif 4 <= kind <= 7 and actor >= 128:
            # Only forward DMA/HDMA commit owners refer to source ordinals.
            src = struct.unpack_from("<I", rows, i + 24)[0]
            if src:
                n = bisect_left(removed, src)
                assert n == len(removed) or removed[n] != src
                struct.pack_into("<I", rows, i + 24, src - n)
    kept.extend(rows[begin:])
    return kept


def compare_pixels(args):
    """Compare each pair at the highest level shared by both profiles."""
    base = args.power_base or args.pixel_base or args.display_base
    other = args.pixels or args.display_writers or args.fields
    before = POWER if args.power_base else PIXEL if args.pixel_base else DISPLAY
    after = PIXEL if args.pixels else fields.BLOCK if args.fields else DISPLAY
    points = [arg for point in args.pixel for arg in ("--pixel", point)]
    left = replay(args.cli, base, args.rom, before, *points)
    right = replay(args.cli, other, args.rom, after, *points)
    assert left["launch_id"] != right["launch_id"]
    for key in (
        "f_start",
        "f_end",
        "input_movie_sha256",
        "media_sha256",
        "opening",
        "closing",
        "native_rows",
        "native_rows_sha256",
        "renderer_reads",
    ):
        assert left[key] == right[key], key
    omit_oam = before == PIXEL and after == DISPLAY
    snapshots = [
        m for m in right["terminal_snapshots"] if not (omit_oam and m["memory_type"] == "snesSpriteRam")
    ]
    assert snapshots == left["terminal_snapshots"]
    result = right["result"].copy()
    pixels = result["pixels"]
    if before == POWER:
        result.pop("pixels")
    if after == fields.BLOCK:
        assert before == DISPLAY and pixels["fields"]["interlaced_frames"] == 0
        assert pixels["format"] == "mesen-snes-fields-bgr555-le-1"
        assert pixels["fields"]["copied_buffers"] == 0
        shared = pixels.copy()
        shared.pop("fields")
        assert len(pixels["examples"]) == len(args.pixel)
        shared["examples"] = []
        for item in pixels["examples"]:
            point = item.copy()
            owner = point.pop("field_source")
            assert owner["frame"] == point["frame"]
            assert owner["kind"] == ("border" if point["padding"] else "current")
            if not point["padding"]:
                assert owner["odd"] == (point["frame"] % 2 == 0) and not owner["interlaced_pair"]
            shared["examples"].append(point)
        shared["last_selected_frame"] = {
            k: v for k, v in shared["last_selected_frame"].items() if k != "field"
        }
        shared["format"] = "mesen-snes-progressive-bgr555-le-1"
        result["pixels"] = shared
    if omit_oam:
        shared = pixels.copy()
        del shared["display_writers"]
        result["pixels"] = shared
    assert result == left["result"]

    def rows(root, block, halts):
        for path, scope, fixed in members(root):
            frame = scope["f_end"] - 1
            assert frame not in halts
            halts[frame] = {k: v for k, v in fixed.items() if k != "input.movie"}
            if omit_oam and block in WRITERS:
                del halts[frame]["snapshots/oam.bin"]
            yield from frame_data(
                path, block, keep_alu=True, keep_sram=True, keep_pixels=before in OUTPUTS, project_to=before
            )

    a, b = {}, {}
    count = 0
    sources = None
    if before == DISPLAY:
        sources = TransferSources(args.rom.read_bytes()[left["declared_copier_header_bytes"] :])
    for old, new in zip(rows(base, before, a), rows(other, after, b), strict=True):
        assert old == new and old[0] == left["f_start"] + count, ("native row or fence changed", old[0])
        if sources:
            sources.frame(*new)
        count += 1
    assert count == left["f_end"] - left["f_start"] == pixels["verified_frames"]
    assert len(a) == left["windows"] and len(b) == right["windows"]
    shared = sorted(a.keys() & b.keys())
    assert shared and shared[-1] == left["f_end"] - 1
    for f in shared:
        assert a[f] == b[f] and "terminal-state.json" in a[f], ("different terminal state or memory", f)
    receipt = dict(
        frames=count,
        windows=[len(a), len(b)],
        shared_halts=shared,
        cli_sha256=digest(args.cli),
        input_movie_sha256=left["input_movie_sha256"],
        native_rows=left["native_rows"],
        native_rows_sha256=left["native_rows_sha256"],
        renderer_reads=left["renderer_reads"],
        manifest_chains=[x["manifest_chain_sha256"] for x in (left, right)],
        output_stream_sha256=pixels["output_stream_sha256"],
        pixel_stream_sha256=pixels["pixel_stream_sha256"],
    )
    if after == fields.BLOCK:
        receipt["fields"] = pixels["fields"]
        if args.pixel:
            receipt["compared_pixels"] = [
                dict(
                    frame=p["frame"],
                    x=p["x"],
                    y=p["y"],
                    bgr555=p["bgr555"],
                    explanation_sha256=hashlib.sha256(
                        json.dumps(p, sort_keys=True, separators=(",", ":")).encode()
                    ).hexdigest(),
                )
                for p in left["result"]["pixels"]["examples"]
            ]
    if after in WRITERS:
        receipt["blocks"] = [before, after]
        receipt["display_stream_sha256"] = pixels["display_writers"]["display_stream_sha256"]
    if sources:
        receipt["transfer_sources"] = sources.summary(pixels["display_writers"])
    with args.output.open("x") as stream:
        print(json.dumps(receipt, indent=2), file=stream)
    print(json.dumps(receipt))


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    base = parser.add_mutually_exclusive_group(required=True)
    base.add_argument("--basic", type=Path)
    base.add_argument("--stack-base", type=Path)
    base.add_argument("--index-base", type=Path)
    base.add_argument("--immediate-base", type=Path)
    base.add_argument("--sram-base", type=Path)
    base.add_argument("--alu-base", type=Path)
    base.add_argument("--power-base", type=Path)
    base.add_argument("--pixel-base", type=Path)
    base.add_argument("--display-base", type=Path)
    for name in ("rom", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    pair = parser.add_mutually_exclusive_group(required=True)
    pair.add_argument("--accumulator", type=Path)
    pair.add_argument("--stack", type=Path)
    pair.add_argument("--index-steps", type=Path)
    pair.add_argument("--immediate", type=Path)
    pair.add_argument("--sram", type=Path)
    pair.add_argument("--alu", type=Path)
    pair.add_argument("--indexed-alu", type=Path)
    pair.add_argument("--pixels", type=Path)
    pair.add_argument("--display-writers", type=Path)
    pair.add_argument("--fields", type=Path)
    parser.add_argument(
        "--pixel",
        action="append",
        default=[],
        metavar="FRAME,X,Y",
        help="compare a progressive pixel and its complete writer history with --fields",
    )
    args = parser.parse_args()
    if args.pixel and not args.fields:
        parser.error("--pixel requires --display-base and --fields")
    if bool(args.power_base) != bool(args.pixels):
        parser.error("use --power-base and --pixels together")
    if args.fields and not args.display_base:
        parser.error("use --display-base with --fields")
    if bool(args.pixel_base or args.display_base) != bool(args.display_writers or args.fields):
        parser.error("use --pixel-base or --display-base with --display-writers")
    if args.pixels or args.display_writers or args.fields:
        compare_pixels(args)
        return
    if args.stack_base and not args.index_steps:
        parser.error("--stack-base requires --index-steps")
    if bool(args.index_base) != bool(args.immediate):
        parser.error("use --index-base and --immediate together")
    if bool(args.immediate_base) != bool(args.sram):
        parser.error("use --immediate-base and --sram together")
    if args.alu_base and not args.indexed_alu:
        parser.error("--alu-base requires --indexed-alu")
    if bool(args.sram_base or args.alu_base) != bool(args.alu or args.indexed_alu):
        parser.error("use --sram-base with --alu or --indexed-alu")
    reference, old_block = next(
        (root, event)
        for root, event in (
            (args.basic, BASIC),
            (args.stack_base, STACK),
            (args.index_base, INDEX),
            (args.immediate_base, IMMEDIATE),
            (args.sram_base, SRAM),
            (args.alu_base, ALU),
        )
        if root
    )
    a = replay(args.cli, reference, args.rom, old_block)
    extension, block = next(
        (root, event)
        for root, event in (
            (args.stack, STACK),
            (args.accumulator, CPU),
            (args.index_steps, INDEX),
            (args.immediate, IMMEDIATE),
            (args.sram, SRAM),
            (args.alu, ALU),
            (args.indexed_alu, INDEXED_ALU),
        )
        if root
    )
    b = replay(args.cli, extension, args.rom, block)
    assert a["launch_id"] != b["launch_id"]
    sram = None
    arithmetic = ArithmeticProjection(old_block) if args.alu or args.indexed_alu else None
    if arithmetic:
        b["opening"] = arithmetic.fence(b["opening"])
    if args.sram:
        sram = {"offsets": set(), "reads": 0, "writes": 0, "compared": 0}
        for key in ("sram_reads", "sram_writes"):
            del b["opening"][key]
        b["terminal_snapshots"] = [s for s in b["terminal_snapshots"] if s["memory_type"] != "snesSaveRam"]
    for key in (
        "opening",
        "windows",
        "f_start",
        "f_end",
        "input_movie_sha256",
        "media_sha256",
        "renderer_reads",
        "terminal_snapshots",
    ):
        assert a[key] == b[key], key
    projected, removed, opcodes = hashlib.sha256(), [], Counter()
    count = windows = 0
    stack_bytes = Counter()
    operands = Counter() if args.immediate else None
    right_members = members(extension, extra_sram=bool(args.sram))
    for left, right in zip(members(reference), right_members, strict=True):
        assert left[1:] == right[1:], ("different scope, input, state or memory", windows)
        windows += 1
        before = frames(left[0], old_block, keep_sram=bool(arithmetic), keep_alu=bool(arithmetic))
        after = frames(right[0], block, keep_sram=bool(arithmetic), keep_alu=bool(arithmetic))
        for x, y in zip(before, after, strict=True):
            assert x[0] == y[0] == a["f_start"] + count
            excluded = arithmetic.removed if arithmetic else len(removed)
            opening = arithmetic.fence(y[1]) if arithmetic else dict(y[1], ordinal=y[1]["ordinal"] - excluded)
            assert x[1] == opening, x[0]
            raw = (
                arithmetic.project(y[3], y[1]["ordinal"])
                if arithmetic
                else project(
                    y[3],
                    y[1]["ordinal"],
                    removed,
                    opcodes,
                    stack_bytes,
                    None if args.basic else x[3],
                    operands,
                    sram,
                )
            )
            assert raw == x[3], ("different native event", x[0])
            excluded = arithmetic.removed if arithmetic else len(removed)
            closing = arithmetic.fence(y[2]) if arithmetic else dict(y[2], ordinal=y[2]["ordinal"] - excluded)
            assert x[2] == dict(closing, rows_sha256=hashlib.sha256(raw).hexdigest()), x[0]
            projected.update(raw)
            count += 1
        if sram is not None:
            sram["compared"] += len(sram["offsets"])
    # New ALU reads can observe initial bytes that no copy row touched.
    # All snapshot files and memory ranges were compared above.
    if arithmetic:
        assert b["compared_snapshot_bytes"] >= a["compared_snapshot_bytes"]
    else:
        assert b["compared_snapshot_bytes"] == a["compared_snapshot_bytes"] + (
            sram["compared"] if sram else 0
        )
    assert count == a["f_end"] - a["f_start"] and windows == a["windows"]
    assert projected.hexdigest() == a["native_rows_sha256"]
    extra = (
        b["result"]["interval"]["accumulator_dispatches"] - a["result"]["interval"]["accumulator_dispatches"]
    )
    removed_rows = extra + stack_bytes["pull"] + (sum(operands.values()) if operands else 0)
    if sram is not None:
        removed_rows += sram["writes"]
    if arithmetic:
        old, new = (x["result"]["interval"] for x in (a, b))
        assert all(new[k] == value for k, value in old.items() if k not in ALU_FIELDS)
        assert all(new[k] == old.get(k, 0) + arithmetic.counts[k] for k in ALU_FIELDS)
        removed_rows += sum(arithmetic.counts.values())
    assert excluded == b["native_rows"] - a["native_rows"] == removed_rows
    assert sum(opcodes.values()) == extra
    if sram is not None:
        assert sram["reads"] + sram["writes"] > 0
        old, new = (x["result"]["interval"] for x in (a, b))
        assert sram["reads"] == new["sram_source_reads"]
        assert sram["writes"] == new["sram_byte_writes"]
        assert all(new[k] == value for k, value in old.items())
        assert not opcodes and not stack_bytes
    else:
        assert excluded
    if operands is not None:
        assert operands and not stack_bytes
        old, new = (x["result"]["interval"] for x in (a, b))
        assert operands["rom"] == new["verified_prg_operand_reads"]
        assert operands["rom"] == new["verified_rom_reads"] - old["verified_rom_reads"]
        assert operands["wram"] == new["wram_reads"] - old["wram_reads"]
    elif sram is not None:
        assert block == SRAM
    elif arithmetic:
        assert block in (ALU, INDEXED_ALU)
    elif args.stack_base:
        assert not stack_bytes and any(opcodes[hex(code)] for code in (0xC8, 0x88, 0xE8, 0xCA))
    else:
        assert block in (STACK, INDEX) or not stack_bytes
        assert a["result"]["interval"]["accumulator_dispatches"] == 0
    delta = {}
    for key, left in a["result"]["readers"].items():
        right = b["result"]["readers"][key]
        field = "via_wram" if left["read_width_bytes"] == 1 else "both_via_wram"
        delta[key] = right[field] - left[field]
        assert delta[key] >= 0 and left["reads"] == right["reads"], key
    receipt = dict(
        frames=count,
        windows=windows,
        cli_sha256=digest(args.cli),
        input_movie_sha256=a["input_movie_sha256"],
        manifest_chains=[x["manifest_chain_sha256"] for x in (a, b)],
        native_rows=[x["native_rows"] for x in (a, b)],
        projected_sha256=projected.hexdigest(),
        renderer_reads=a["renderer_reads"],
        added_opcodes=opcodes,
        stack_bytes=stack_bytes,
        extra_reads_via_wram=delta,
    )
    if arithmetic:
        receipt["arithmetic"] = dict(arithmetic.counts, retired_opcodes=arithmetic.opcodes)
        receipt["computed"] = {k: v["computed"] for k, v in b["result"]["readers"].items()}
        if args.alu_base:
            previous = {k: v["computed"] for k, v in a["result"]["readers"].items()}
            receipt["extra_computed"] = {k: v - previous[k] for k, v in receipt["computed"].items()}
    if operands is not None:
        receipt["operand_bytes"] = operands
    if sram is not None:
        sram["offsets"] = len(sram["offsets"])
        receipt["sram"] = sram
    with args.output.open("x") as stream:
        print(json.dumps(receipt, indent=2), file=stream)
    print(json.dumps(receipt))


if __name__ == "__main__":
    main()
