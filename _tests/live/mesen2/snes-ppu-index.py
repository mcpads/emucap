#!/usr/bin/env python3
"""Verify wide palette copies across index steps against independent CPU callbacks.

Select absolute frame and CGRAM byte offset pairs with one consumed version,
a direct wide ROM load, a wide WRAM store and DMA to CGDATA. The older stack
profile must leave both lanes open. Each index operation must agree with
the actual X and Y registers at the following instruction.
"""

import argparse
from bisect import bisect_left
import hashlib
import json
from pathlib import Path
import runpy

from recording_archive import digest
from support import ROOT

cpu = runpy.run_path(str(Path(__file__).with_name("snes-ppu-nmi.py")))
projection = cpu["projection"]
write_json = cpu["write_json"]
# Each pair gives the signed changes to X and Y.
STEPS = {0xE8: (1, 0), 0xCA: (-1, 0), 0xC8: (0, 1), 0x88: (0, -1)}


def stable(row):
    # Additional dispatches renumber native rows, including DMA references.
    return {k: v for k, v in row.items() if k not in ("ordinal", "source_ordinal")}


def paths(before, after):
    """Identify the same transfer in two independently verified campaigns."""
    for k in ("byte_offset", "word_value", "reads"):
        assert before[k] == after[k]
    assert stable(before["first_use"]) == stable(after["first_use"])
    stages = []
    for lane in ("low", "high"):
        former, current = before[lane], after[lane]
        assert former["unresolved"] == "no_adjacent_load" and former["prg_offset"] is None
        assert current["unresolved"] is None and current["omitted_after_first_step"] == 0
        steps = current["steps"]
        store = next(i for i, s in enumerate(steps) if s["kind"] == "wram_write")
        assert [stable(s) for s in steps[store:]] == [stable(s) for s in former["steps"]]
        assert steps[0]["kind"] == "rom" and steps[0]["offset"] == current["prg_offset"]
        assert steps[0]["lane"] == steps[store]["lane"] == lane
        assert all(s["kind"] == "preserve_a" for s in steps[1:store])
        assert any(s["opcode"] in STEPS for s in steps[1:store])
        expected = ["wram", "cgram_latch", "cgram_write"] if lane == "low" else ["wram", "cgram_write"]
        assert [s["kind"] for s in steps[store + 1 :]] == expected
        source = steps[store + 1]
        assert source["target_port"] == 0x2122 and source["offset"] == steps[store]["offset"]
        assert steps[store + 2]["source_ordinal"] == source["ordinal"]
        assert steps[-1]["offset"] == after["byte_offset"]
        stages.append(steps[: store + 1])
    assert after["low"]["steps"][-1] == after["high"]["steps"][-1]
    low, high = stages
    assert [s["dispatch_ordinal"] for s in low] == [s["dispatch_ordinal"] for s in high]
    assert low[-1]["frame"] == high[-1]["frame"] == low[0]["frame"] == high[0]["frame"]
    return stages


def verify(stages, instructions, word):
    low, high = stages
    value = low[0]["value"] | high[0]["value"] << 8
    assert word["word_value"] == value & 0x7FFF
    ticks = [s["clock"]["tick"] for s in instructions]
    start = bisect_left(ticks, low[0]["master"]) - 1
    assert 0 <= start and start + len(low) < len(instructions)
    for j, pair in enumerate(zip(low, high, strict=True)):
        i = start + j
        state = instructions[i]["payload"]
        assert not state["ps"] & 0x20
        if j:
            assert state["a"] == value
        for s in pair:
            assert s["dispatch_ordinal"] == low[0]["dispatch_ordinal"] + j
            assert s["frame"] == instructions[i]["frame"] and ticks[i] <= s["master"] <= ticks[i + 1]
            assert (s["pc"], s["opcode"]) == (state["pc"], state["opcode"])
            if s["kind"] == "preserve_a":
                assert s["accumulator_before"] == state["a"]
        if state["opcode"] in STEPS:
            next_state = instructions[i + 1]["payload"]
            mask = 0xFF if state["ps"] & 0x10 else 0xFFFF
            for reg, delta in zip(("x", "y"), STEPS[state["opcode"]]):
                assert next_state[reg] == (state[reg] + delta) & mask
    return dict(
        frame=word["first_use"]["frame"],
        address=word["byte_offset"],
        reads=word["reads"],
        prg_offsets=[s[0]["offset"] for s in stages],
        load_pc=low[0]["pc"],
        store_pc=low[-1]["pc"],
        opcodes=[s["opcode"] for s in low],
        write_frame=low[-1]["frame"],
    )


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("rom", "stack", "index-steps", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    parser.add_argument(
        "--palette", nargs=2, type=int, action="append", required=True, metavar=("FRAME", "OFFSET")
    )
    args = parser.parse_args()
    if len(set(map(tuple, args.palette))) != len(args.palette):
        parser.error("Duplicate frame and offset")
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    args.output.mkdir(mode=0o700, parents=True)
    source = (args.index_steps / "input.movie").read_bytes()
    movie = source.splitlines(True)
    input_digest = hashlib.sha256(source).hexdigest()
    media = digest(args.rom)
    pins, seen, cases = {}, set(), {}
    for frame, offset in args.palette:
        runs, examples = [], []
        for root, block in ((args.stack, projection["STACK"]), (args.index_steps, projection["INDEX"])):
            report = projection["replay"](
                args.bin / "emucap",
                root,
                args.rom,
                block,
                "--reader",
                "palette",
                "--frame",
                str(frame),
                "--address",
                str(offset),
            )
            pin = (report["launch_id"], report["manifest_chain_sha256"])
            pins.setdefault(block, pin)
            assert pins[block] == pin
            seen.add(pin[0])
            assert report["f_start"] == 1 and report["f_end"] == len(movie) + 1
            assert report["media_sha256"] == media and report["input_movie_sha256"] == input_digest
            stats = report["result"]["readers"]["palette"]
            (word,) = stats["examples"]
            assert stats["first_uses"] == 1 and stats["reads"] == word["reads"] > 0
            assert word["first_use"]["frame"] == frame and word["byte_offset"] == offset
            write_json(args.output / f"{block}-{frame}-{offset}.json", report)
            runs.append(report)
            examples.append(word)
        prior, indexed = runs
        assert len(seen) == 2
        for key in ("opening", "terminal_snapshots", "input_movie_sha256", "renderer_reads", "query"):
            assert prior[key] == indexed[key], key
        assert stable(prior["closing"]) == stable(indexed["closing"])
        stages = paths(*examples)
        cases.setdefault(stages[0][-1]["frame"], []).append((stages, examples[1]))
    verified = []
    for group in cpu["windows"](cases):
        start, end = max(1, group[0] - 1), min(len(movie) + 1, group[-1] + 2)
        launch, pin, ins, _ = cpu["collect"](args, args.output / f"cpu-{start}", indexed, movie, start, end)
        assert launch not in seen
        seen.add(launch)
        for frame in group:
            for stages, word in cases[frame]:
                verified.append(dict(verify(stages, ins, word), witness=pin))
    assert len(verified) == len(args.palette)
    receipt = dict(campaigns=pins, launches=len(seen), cases=verified)
    write_json(args.output / "passed.json", receipt)
    print(json.dumps(receipt))


if __name__ == "__main__":
    main()
