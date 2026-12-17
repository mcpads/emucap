"""Verify selected SNES SRAM byte copies against independent CPU and PRG callbacks.

Use a reset-origin campaign and physical SRAM offsets. Select adjacent
frames together for an instruction split across a frame boundary. Unsupported
addressing modes and transfers outside CPU dispatches fail the probe.
"""

import argparse
import json
import runpy
from collections import defaultdict
from pathlib import Path

from recording_archive import digest
from support import ROOT

cpu = runpy.run_path(str(Path(__file__).with_name("snes-ppu-nmi.py")))
projection = cpu["projection"]
ROW = cpu["capture"]["ROW"]
SRAM_READ, SRAM_WRITE = 17, 18


def frame_rows(root, selected, block=projection["SRAM"], *, expected=None):
    for bundle, scope, _ in projection["members"](root):
        if not any(scope["f_start"] <= f < scope["f_end"] for f in selected):
            continue
        for frame, opening, closing, raw in projection["frames"](bundle, block):
            if frame in selected:
                if expected:
                    for ordinal, service in expected.get(frame, {}).items():
                        pos = (ordinal - opening["ordinal"] - 1) * ROW.size
                        assert 0 <= pos <= len(raw) - ROW.size
                        assert ROW.unpack_from(raw, pos) == service, (frame, ordinal)
                yield frame, opening["cpu"], closing["rows_sha256"], raw


def program_bytes(rom, ins, reads, end):
    """Reconstruct the instruction from the actual cartridge services."""
    state = ins["payload"]
    data = []
    prior = ins["clock"]["tick"]
    for event in reads:
        p = event["payload"]
        if p["operation"] not in (2, 3):
            continue
        tick = event["clock"]["tick"]
        assert prior < tick <= end
        prior = tick
        pc = (state["pc"] & 0xFF0000) | ((state["pc"] + len(data)) & 0xFFFF)
        assert p["bus_address"] == p["pc"] == pc
        assert p["operation"] == (3 if data else 2)
        assert 0 <= p["content_offset"] < len(rom)
        assert p["value"] == rom[p["content_offset"]]
        data.append(p["value"])
    assert data and data[0] == state["opcode"]
    return data, prior


def check_move(code, before, after, rows):
    assert len(code) == 3 and len(rows) == 2
    read, write = rows
    assert read[6] in (1, 2, SRAM_READ) and write[6] in (4, SRAM_WRITE)
    assert read[2] >> 24 == write[2] >> 24 == 1
    assert read[2] & 0xFFFFFF == (code[2] << 16) | before["x"]
    assert write[2] & 0xFFFFFF == (code[1] << 16) | before["y"]
    assert read[5] == write[5] and read[0] < write[0]
    assert after["dbr"] == code[1] and after["a"] == (before["a"] - 1) & 0xFFFF
    mask = 0xFF if before["ps"] & 0x10 else 0xFFFF
    delta = 1 if code[0] == 0x54 else -1
    for reg in ("x", "y"):
        assert after[reg] == (before[reg] + delta) & mask


def check_accumulator(code, before, after, rows, *, load_kind=SRAM_READ, store_kind=SRAM_WRITE):
    # Absolute, absolute long and absolute long indexed LDA / STA.
    op = code[0]
    assert op in (0xAD, 0x8D, 0xAF, 0x8F, 0xBF, 0x9F), hex(op)
    assert len(code) == (3 if op in (0xAD, 0x8D) else 4)
    load = op in (0xAD, 0xAF, 0xBF)
    address = int.from_bytes(code[1:], "little")
    if len(code) == 3:
        address |= before["dbr"] << 16
    elif op in (0xBF, 0x9F):
        address += before["x"]
    width = 1 if before["ps"] & 0x20 else 2
    assert len(rows) == width
    for j, row in enumerate(rows):
        assert row[6] == (load_kind if load else store_kind)
        assert row[2] >> 24 == (1 if width == 1 else j + 2)
        assert row[2] & 0xFFFFFF == (address + j) & 0xFFFFFF
        assert row[5] == ((after if load else before)["a"] >> (8 * j)) & 255
    if not load:
        assert before["a"] == after["a"]
    elif width == 1:
        assert before["a"] >> 8 == after["a"] >> 8


def verify(frames, rom, instructions, events, distinct=None):
    """Use absolute dispatch numbers, including a leading, previously decoded opcode."""
    first_frame, opened, _, _ = frames[0]
    by_dispatch = defaultdict(list)
    for frame, _, _, _ in frames:
        for count, event in events[frame]:
            assert event["frame"] == frame
            by_dispatch[count - 1].append(event)
    # The decode callback can precede a frame halt while its serviced fetch
    # belongs to the next interval. That dispatch has no new instruction event.
    leading = sum(e["payload"]["operation"] == 2 for e in by_dispatch[-1])
    assert leading <= 1
    groups = defaultdict(list)
    touched = set()
    coverage = {}
    for frame, _, _, raw in frames:
        n = 0
        for row in ROW.iter_unpack(raw):
            if row[6] in (SRAM_READ, SRAM_WRITE):
                assert 1 <= row[2] >> 24 <= 3, "expected a CPU copy"
                touched.add(row[1])
                n += 1
            if row[6] in (1, 2, 3, 4, SRAM_READ, SRAM_WRITE) and 1 <= row[2] >> 24 <= 3:
                groups[row[1]].append(row)
        coverage[frame] = n
    assert touched, f"no selected SRAM operations from frame {first_frame}"
    sites = {}
    trailing = 0
    if distinct is None:
        distinct = defaultdict(set)
    for dispatch in sorted(touched):
        i = dispatch - opened - leading - 1
        assert 0 <= i < len(instructions) - 1, "include the adjacent frame to complete the dispatch"
        ins, nxt = instructions[i : i + 2]
        before, after = ins["payload"], nxt["payload"]
        end = nxt["clock"]["tick"]
        reads, rows = by_dispatch[i], groups[dispatch]
        code, prior = program_bytes(rom, ins, reads, end)
        key = f"{before['pc']:06x}/{code[0]:02x}"
        site = sites.setdefault(key, {"dispatches": 0, "reads": 0, "writes": 0, "prg_data": 0})
        site["dispatches"] += 1
        # Interrupt entry can service additional cartridge reads after a
        # completed move, before the next instruction callback.
        data = []
        for event in reads:
            if event["payload"]["operation"] == 0:
                assert prior < event["clock"]["tick"] <= end
                if event["clock"]["tick"] <= rows[-1][0]:
                    data.append(event)
                else:
                    trailing += 1
        assert len(data) == sum(r[6] == 1 for r in rows)
        for tick, _, packed, offset, pc, value, kind, opcode in rows:
            assert before["pc"] == pc and before["opcode"] == opcode, (first_frame, i, hex(pc))
            assert prior < tick <= end
            prior = tick
            if kind == 1:
                (read,) = [e for e in data if e["clock"]["tick"] == tick]
                assert read["payload"]["bus_address"] == packed & 0xFFFFFF
                assert read["payload"]["content_offset"] == offset < len(rom)
                assert read["payload"]["value"] == value == rom[offset]
                distinct["prg_data"].add(offset)
                site["prg_data"] += 1
            elif kind in (SRAM_READ, SRAM_WRITE):
                access = "reads" if kind == SRAM_READ else "writes"
                distinct[access].add(offset)
                site[access] += 1
        if code[0] in (0x44, 0x54):
            check_move(code, before, after, rows)
        else:
            check_accumulator(code, before, after, rows)
    assert sum(coverage.values()) == sum(s["reads"] + s["writes"] for s in sites.values())
    return {
        "frames": coverage,
        "sites": sites,
        "leading_opcode_fetches": leading,
        "trailing_cartridge_reads": trailing,
    }


def groups(selected):
    # A pair can cover a move straddling two CPU/PPU boundaries.
    remaining = sorted(selected, reverse=True)
    while remaining:
        start = remaining.pop()
        end = start + 1
        if remaining and remaining[-1] == end:
            end = remaining.pop() + 1
        yield start, end


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    for key in ("rom", "sram", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--frame", type=int, required=True, action="append")
    parser.add_argument("--require-all", action="store_true", help="account for every recorded SRAM access")
    args = parser.parse_args()
    selected = set(args.frame)
    if len(selected) != len(args.frame):
        parser.error("specify each frame once")
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    root = args.sram.resolve()
    cli = args.bin / "emucap"
    movie = (root / "input.movie").read_bytes().splitlines(True)
    if not selected <= set(range(1, len(movie) + 1)):
        parser.error("frame outside the recorded movie")
    inputs = {
        p: digest(p)
        for p in (args.rom, cli, args.bin / "emucap-mcp", root / "input.movie", root / "campaign.jsonl")
    }
    report = projection["replay"](cli, root, args.rom, projection["SRAM"], "--examples", "0")
    assert report["media_sha256"] == inputs[args.rom]
    assert report["input_movie_sha256"] == inputs[root / "input.movie"]
    assert (report["f_start"], report["f_end"]) == (1, len(movie) + 1)
    rom = args.rom.read_bytes()
    args.output.mkdir(mode=0o700)
    seen = {report["launch_id"]}
    results = []
    distinct = defaultdict(set)
    frames = iter(frame_rows(root, selected))
    for start, end in groups(selected):
        current = [next(frames) for _ in range(start, end)]
        assert [r[0] for r in current] == list(range(start, end))
        launch, pin, instructions, events = cpu["collect"](
            args, args.output / f"cpu-{start}", report, movie, start, end, extra="snes_content_read"
        )
        assert launch not in seen
        seen.add(launch)
        case = verify(current, rom, instructions, events, distinct)
        case["cpu_callbacks"] = len(instructions)
        case["cartridge_callbacks"] = sum(map(len, events.values()))
        case["rows_sha256"] = [r[2] for r in current]
        case["manifest_sha256"] = pin
        results.append(case)
        print(json.dumps(case), flush=True)
    assert next(frames, None) is None
    totals = {
        key: sum(site[key] for case in results for site in case["sites"].values())
        for key in ("dispatches", "reads", "writes", "prg_data")
    }
    interval = report["result"]["interval"]
    complete = (totals["reads"], totals["writes"]) == (
        interval["sram_source_reads"],
        interval["sram_byte_writes"],
    )
    assert not args.require_all or complete, "selected CPU frames leave recorded SRAM rows unchecked"
    assert all(digest(p) == expected for p, expected in inputs.items())
    cpu["write_json"](
        args.output / "passed.json",
        {
            "manifest_chain_sha256": report["manifest_chain_sha256"],
            "native_rows_sha256": report["native_rows_sha256"],
            "cli_sha256": inputs[cli],
            "control_sha256": inputs[args.bin / "emucap-mcp"],
            "launches": len(seen),
            "all_recorded_sram_rows_checked": complete,
            "totals": totals,
            "distinct_byte_offsets": {k: len(distinct[k]) for k in ("prg_data", "reads", "writes")},
            "cases": results,
        },
    )


if __name__ == "__main__":
    main()
