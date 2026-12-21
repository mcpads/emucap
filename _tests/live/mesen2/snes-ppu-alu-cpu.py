#!/usr/bin/env python3
"""Cross-check arithmetic with separately collected CPU and cartridge callbacks.

Select a range of program counters in cartridge code with memory stores to
WRAM or SRAM. Unsupported opcodes are skipped. Include the start and
end of the routine in the selected frames. Joined pairs can cover dispatches
split over frame boundaries. Data from WRAM is checked against the actual
instruction, effective address, processor transitions and the replay ledger.

With --pixels CAMPAIGN --pixel FRAME,X,Y, follow direct ROM copies for
the selected color input. Check each named CPU service by native ordinal,
then verify the full dispatch in a separate launch. Extra --frame values
can provide context for a dispatch that crosses a frame boundary.
"""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import runpy

from recording_archive import digest
from support import ROOT

sram = runpy.run_path(str(Path(__file__).with_name("snes-ppu-sram-cpu.py")))
cpu, projection, ROW = sram["cpu"], sram["projection"], sram["ROW"]
IMMEDIATE = {0x09, 0x29, 0x69}
RMW = {0x2E, 0xCE, 0xEE, 0x3E, 0xDE, 0xFE}
ARITHMETIC = IMMEDIATE | RMW | {0x0A, 0x2A, 0x1A, 0x3A, 0xEB, 0x18, 0x0D, 0x1D}
LOADS = {0x68, 0xA5, 0xA9, 0xAD, 0xAF, 0xB9, 0xBD, 0xBF}
ZERO = {0x9C, 0x9E}
STORES = ZERO | {0x48, 0x85, 0x8D, 0x8F, 0x99, 0x9D, 0x9F}
CHECKED = ARITHMETIC | LOADS | STORES | {0x80}
INDEXED = {0x1D, 0x3E, 0xDE, 0xFE, 0x80}


def pixel_targets(point, screen):
    """Bind the requested input to exact CPU byte services, including both lanes of wide copies."""
    assert not point["padding"] and screen in point["composition"]["color_inputs"]
    layer = point[screen]
    words = [layer.get("map"), *layer.get("chr", []), layer.get("palette")]
    kinds = {"rom": 1, "wram": 2, "wram_write": 4, "sram": 17, "sram_write": 18}
    tags = {"byte": 1, "low": 2, "high": 3}
    expected = defaultdict(dict)
    targets = {}
    paths = []
    for word in filter(None, words):
        for lane in ("low", "high") if "high" in word else ("low",):
            path = word[lane]
            assert path["origin"] == "rom" and path.get("omitted_after_first_step", 0) == 0
            first = path["steps"][0]
            assert first["kind"] == "rom" and first["offset"] == path["prg_offset"]
            steps = []
            for s in path["steps"]:
                if "channel" in s:
                    continue
                assert s["kind"] in kinds and s["opcode"] in LOADS | STORES, "unsupported CPU copy"
                # The CLI reports a zero-based dispatch ordinal. Native rows
                # carry the counter after the opcode entered the CPU.
                n, ordinal = s["dispatch_ordinal"] + 1, s["ordinal"]
                pc, opcode = s["pc"], s["opcode"]
                assert targets.setdefault(n, (pc, opcode)) == (pc, opcode)
                row = (
                    s["master"],
                    n,
                    tags[s["lane"]] << 24 | s["bus_address"],
                    s["offset"],
                    pc,
                    s["value"],
                    kinds[s["kind"]],
                    opcode,
                )
                assert expected[s["frame"]].setdefault(ordinal, row) == row
                steps.append(ordinal)
            paths.append(
                dict(reader=word["reader"], lane=lane, prg_offset=path["prg_offset"], cpu_rows=steps)
            )
    assert targets, "the selected input has no CPU copy"
    result = dict(
        frame=point["frame"],
        x=point["x"],
        y=point["y"],
        screen=screen,
        output_sha256=point["output_sha256"],
        bgr555=point["bgr555"],
        paths=paths,
        cpu_rows=sum(map(len, expected.values())),
    )
    return targets, expected, result


def addresses(code, before, width):
    op = code[0]
    if op in (0xA5, 0x85):
        assert not before["emulation"] and len(code) == 2
        return [(before["d"] + code[1] + j) & 0xFFFF for j in range(width)]
    if op in (0x48, 0x68):
        assert not before["emulation"] and len(code) == 1
        start = before["sp"] + (1 if op == 0x68 else 1 - width)
        return [(start + j) & 0xFFFF for j in range(width)]
    if op in IMMEDIATE or op == 0xA9:
        assert len(code) == 1 + width
        pc = before["pc"]
        return [(pc & 0xFF0000) | ((pc + j + 1) & 0xFFFF) for j in range(width)]
    long_address = op in (0xAF, 0x8F, 0xBF, 0x9F)
    assert len(code) == (4 if long_address else 3)
    base = int.from_bytes(code[1:], "little")
    if not long_address:
        base |= before["dbr"] << 16
    if op in (0xBF, 0x9F, 0x9D, 0x9E, 0xBD, 0x1D, 0x3E, 0xDE, 0xFE):
        base += before["x"]
    if op in (0xB9, 0x99):
        base += before["y"]
    return [(base + j) & 0xFFFFFF for j in range(width)]


def check_word(code, before, after, rows, fetches, site):
    """Use the executed code and register state for addressing and width."""
    op = code[0]
    width = 1 if before["ps"] & 0x20 else 2
    mask = (1 << (8 * width)) - 1
    buses = addresses(code, before, width)
    inputs = [r for r in rows if r[6] in (1, 2, 3, 17, 21, 22, 23, 24)]
    outputs = [r for r in rows if r[6] in (4, 18)]
    assert len(inputs) == (0 if op in STORES else width)
    assert len(outputs) == (width if op in STORES | RMW else 0)
    site["operand_bytes"] += len(inputs)
    site["committed_bytes"] += len(outputs)
    operand = 0
    for j, (tick, _, packed, offset, _, value, kind, _) in enumerate(inputs):
        assert packed >> 24 == (1 if width == 1 else j + 2)
        assert packed & 0xFFFFFF == buses[j]
        assert (kind >= 21) == (op in ARITHMETIC)
        if kind in (1, 21):
            entry = fetches[tick]
            assert entry["operation"] == (3 if op in IMMEDIATE or op == 0xA9 else 0)
            assert entry["bus_address"] == buses[j] and entry["content_offset"] == offset
            assert entry["value"] == value
            site["cartridge_bytes"] += 1
        else:
            assert tick not in fetches and op not in IMMEDIATE and op != 0xA9
        operand |= value << (j * 8)
    a = before["a"]
    if op in LOADS:
        assert after["a"] == ((a & ~mask) | operand)
    if op in RMW:
        assert not before["emulation"]
        if op in (0x2E, 0x3E):
            result = (operand << 1) | (before["ps"] & 1)
            assert after["ps"] & 1 == int(result > mask)
        else:
            result = operand + (1 if op in (0xEE, 0xFE) else -1)
        assert after["a"] == a
        assert ((after["ps"] >> 7), (after["ps"] >> 1) & 1) == (
            int(bool(result & ((mask + 1) >> 1))),
            int(result & mask == 0),
        )
    else:
        result = 0 if op in ZERO else a
    if op in STORES:
        assert after["a"] == a
    if op in (0x48, 0x68):
        assert after["sp"] == (before["sp"] + (width if op == 0x68 else -width)) & 0xFFFF
    for i, row in enumerate(outputs):
        j = width - 1 - i if op in RMW or op == 0x48 else i
        assert row[2] & 0xFFFFFF == buses[j]
        assert row[2] >> 24 == (0 if op in RMW | ZERO else 1 if width == 1 else j + 2)
        assert row[5] == (result >> (8 * j)) & 255
        if op in RMW:
            assert row[3] == inputs[j][3] and row[0] > inputs[-1][0]


def check_dispatch(rom, before, following, events, rows, sites):
    start, stop = before["clock"]["tick"], following["clock"]["tick"]
    state, after = before["payload"], following["payload"]
    code, _ = sram["program_bytes"](rom, before, events, stop)
    op = code[0]
    site = sites[f"{state['pc']:06x}/{op:02x}"]
    site["dispatches"] += 1
    service = {}
    for event in events:
        tick, payload = event["clock"]["tick"], event["payload"]
        assert start < tick <= stop and tick not in service
        assert 0 <= payload["content_offset"] < len(rom)
        assert payload["value"] == rom[payload["content_offset"]]
        service[tick] = payload
    fetch = next(t for t, p in service.items() if p["operation"] == 2)
    if op in ZERO:
        # STZ has physical commits but no accumulator dispatch marker.
        assert rows and all(r[6] in (4, 18) and r[0] > fetch for r in rows)
    else:
        assert rows and rows[0][6] == 19 and rows[0][0] == fetch
        assert rows[0][5] == state["a"] and rows[0][3] == state["ps"] | (int(state["emulation"]) << 8)
    assert len([r for r in rows if r[6] == 20]) == int(op in ARITHMETIC)
    for row in rows:
        assert start < row[0] <= stop and row[4] == state["pc"] and row[7] == op
    if op in ARITHMETIC:
        last = rows[-1]
        assert last[6] == 20 and last[5] == after["a"]
        flags = last[3]
        assert flags >> 8 == int(after["emulation"])
        pc = state["pc"]
        resume = (pc & 0xFF0000) | ((pc + len(code)) & 0xFFFF)
        if after["pc"] != resume:
            # An interrupt before the next decode changes I and D. Require
            # the hardware read at the return PC and both vector bytes.
            trailing = [p for t, p in service.items() if t > last[0]]
            prefetch, lo, hi = trailing
            assert all(p["operation"] == 0 for p in trailing)
            assert prefetch["bus_address"] == prefetch["pc"] == resume
            assert after["sp"] == (state["sp"] - 4) & 0xFFFF
            assert not state["emulation"] and lo["bus_address"] in (0xFFEA, 0xFFEE)
            assert hi["bus_address"] == lo["bus_address"] + 1
            assert after["pc"] == (lo["value"] | (hi["value"] << 8))
            flags = (flags | 4) & ~8
            site["interrupts"] += 1
        assert flags & 0xFF == after["ps"]
        site["retirements"] += 1
    if op == 0x80:
        assert len(code) == 2 and len(rows) == 1
        offset = int.from_bytes(code[1:], "little", signed=True)
        pc = state["pc"]
        assert after["pc"] == (pc & 0xFF0000) | ((pc + 2 + offset) & 0xFFFF)
        assert after["a"] == state["a"] and after["ps"] == state["ps"]
    elif op in IMMEDIATE | RMW | LOADS | STORES | {0x0D, 0x1D}:
        check_word(code, state, after, rows, service, site)
    else:
        assert len(code) == 1 and len(rows) == 2


class Comparison:
    def __init__(self, rom, pc, block, *, targets=None):
        self.rom = rom
        self.checked = CHECKED - INDEXED if block == projection["ALU"] else CHECKED
        self.pc = pc
        self.targets = targets
        self.matched = set()
        self.sites = defaultdict(Counter)
        self.pending = None
        self.coverage = {}

    def match(self, dispatch, pc, opcode):
        if self.targets is not None:
            return self.targets.get(dispatch) == (pc, opcode)
        return self.pc[0] <= pc <= self.pc[1] and opcode in self.checked

    def observe(self, frames, instructions, events):
        """An instruction can straddle independently recorded prefixes."""
        first, opened = frames[0][:2]
        reads, actual = defaultdict(list), defaultdict(list)
        leading = sum(n == 0 and e["payload"]["operation"] == 2 for n, e in events[first])
        assert leading <= 1
        base = opened + leading
        for frame, _, digest_rows, raw in frames:
            assert frame not in self.coverage
            self.coverage[frame] = digest_rows
            for n, event in events[frame]:
                assert event["frame"] == frame
                reads[base + n].append(event)
            for row in ROW.iter_unpack(raw):
                if row[6] in (1, 2, 3, 4, 17, 18, 19, 20, 21, 22, 23, 24) and self.match(
                    row[1], row[4], row[7]
                ):
                    actual[row[1]].append(row)
        by_dispatch = {base + i: ins for i, ins in enumerate(instructions, 1)}
        if self.pending:
            expected_frame, n, ins, prior_reads, prior_rows = self.pending
            assert expected_frame == first and n == base, "include consecutive frames at a split dispatch"
            by_dispatch[n] = ins
            reads[n][:0] = prior_reads
            actual[n][:0] = prior_rows
            self.pending = None
        for n, ins in by_dispatch.items():
            state = ins["payload"]
            if self.match(n, state["pc"], state["opcode"]):
                rows = actual.pop(n, [])
                if n + 1 in by_dispatch:
                    try:
                        check_dispatch(self.rom, ins, by_dispatch[n + 1], reads[n], rows, self.sites)
                        if self.targets is not None:
                            assert n not in self.matched
                            self.matched.add(n)
                    except (AssertionError, KeyError, ValueError) as error:
                        raise AssertionError(
                            (ins["frame"], n, hex(state["pc"]), hex(state["opcode"]))
                        ) from error
                else:
                    self.pending = (frames[-1][0] + 1, n, ins, reads[n], rows)
        assert not actual, ("unmatched native dispatch, include preceding frame", list(actual)[:3])

    def finish(self):
        assert not self.pending, "include the next frame to check the last dispatch"
        assert self.sites, "no dispatch in the selected PC and frame range"
        totals = sum(self.sites.values(), Counter())
        out = dict(native_frame_digests=self.coverage, sites=self.sites, totals=totals)
        if self.targets is not None:
            assert self.matched == self.targets.keys(), "missing selected CPU dispatches"
            out["dispatch_ordinals"] = sorted(n - 1 for n in self.matched)
        else:
            out["pc"] = self.pc
        return out


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    for key in ("rom", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--alu", type=Path)
    source.add_argument("--pixels", type=Path)
    parser.add_argument("--pixel", metavar="FRAME,X,Y")
    parser.add_argument("--screen", choices=("main", "sub", "previous_main"))
    parser.add_argument("--frame", action="append", type=int, default=[])
    parser.add_argument("--pc", nargs=2, metavar=("FIRST", "LAST"), type=lambda s: int(s, 0))
    args = parser.parse_args()
    if args.pixels:
        if not args.pixel or args.pc:
            parser.error("--pixels requires --pixel FRAME,X,Y and selects its own dispatches")
    elif not args.frame or not args.pc or args.pixel or args.screen:
        parser.error("use --alu with --frame and --pc, or --pixels with --pixel")
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    root = (args.alu or args.pixels).resolve()
    movie = (root / "input.movie").read_bytes().splitlines(True)
    selected = set(args.frame)
    if len(selected) != len(args.frame) or not selected <= set(range(1, len(movie) + 1)):
        parser.error("select distinct frames inside the movie")
    if args.pc and not 0 <= args.pc[0] <= args.pc[1] <= 0xFFFFFF:
        parser.error("invalid inclusive PC range")
    cli = args.bin / "emucap"
    inputs = {
        p: digest(p)
        for p in (
            args.rom,
            cli,
            args.bin / "emucap-mcp",
            root / "input.movie",
            root / "campaign.jsonl",
        )
    }
    block = projection["read"](root / "full.json")["event_block"]
    if args.pixels:
        assert block in projection["OUTPUTS"]
    else:
        assert block in (projection["ALU"], projection["INDEXED_ALU"])
    options = ["--pixel", args.pixel] if args.pixel else []
    report = projection["replay"](cli, root, args.rom, block, "--examples", "0", *options)
    assert (
        report["media_sha256"] == inputs[args.rom]
        and report["input_movie_sha256"] == inputs[root / "input.movie"]
    )
    assert (report["f_start"], report["f_end"]) == (1, len(movie) + 1)
    targets = expected = pixel = None
    if args.pixel:
        (point,) = report["result"]["pixels"]["examples"]
        targets, expected, pixel = pixel_targets(point, args.screen or "main")
        selected.update(expected)
    args.output.mkdir(mode=0o700)
    seen = {report["launch_id"]}
    windows = []
    frames = iter(sram["frame_rows"](root, selected, block, expected=expected))
    comparison = Comparison(args.rom.read_bytes(), args.pc, block, targets=targets)
    for start, end in sram["groups"](selected):
        current = [next(frames) for _ in range(start, end)]
        assert [r[0] for r in current] == list(range(start, end))
        launch, pin, instructions, events = cpu["collect"](
            args, args.output / f"cpu-{start}-{end}", report, movie, start, end, extra="snes_content_read"
        )
        assert launch not in seen
        seen.add(launch)
        comparison.observe(current, instructions, events)
        windows.append(
            dict(
                f_start=start,
                f_end=end,
                launch_id=launch,
                manifest_sha256=pin,
                instructions=len(instructions),
                cartridge_reads=sum(map(len, events.values())),
            )
        )
        print(json.dumps(windows[-1]), flush=True)
    assert next(frames, None) is None
    passed = comparison.finish()
    if pixel:
        passed["pixel"] = pixel
    passed.update(
        windows=windows,
        manifest_chain_sha256=report["manifest_chain_sha256"],
        media_sha256=report["media_sha256"],
        input_movie_sha256=report["input_movie_sha256"],
        runtime_components_sha256=report["runtime_components_sha256"],
        cli_sha256=inputs[cli],
        control_sha256=inputs[args.bin / "emucap-mcp"],
    )
    assert all(digest(p) == h for p, h in inputs.items())
    cpu["write_json"](args.output / "passed.json", passed)
    print(json.dumps(passed["totals"]))


if __name__ == "__main__":
    main()
