#!/usr/bin/env python3
"""Cross-check Mode 7 data paths that become complete through NMI saves.

Use two reset campaigns over the same short input. The accumulator run must
leave the expected WRAM writes unresolved. The later profile must recover them.
Collect CPU and NMI callbacks in new launches around the actual writes.
This probe expects wide PHA/PLA, a low-byte data path and one NMI per
affected frame. Other frames provide context and may contain any number of
interrupts. An equal register value alone cannot establish an interrupt.
"""

import argparse
from bisect import bisect_left
import json
from pathlib import Path
import runpy

from recording_archive import digest
from support import ROOT

capture = runpy.run_path(str(Path(__file__).with_name("snes-ppu-lineage.py")))
projection = runpy.run_path(str(Path(__file__).with_name("snes-ppu-projection.py")))
session, write_json = capture["session"], capture["write_json"]


def collect(args, root, campaign, movie, start, end, *, extra="snes_interrupt_delivery"):
    """Run the same prefix and arm instruction and companion callbacks near the stores."""
    assert extra in ("snes_interrupt_delivery", "snes_content_read")
    classes = ["frame_boundary", "snes_cpu_instruction", extra, "frame_completed"]
    with session(args, root, args.rom) as (control, status):
        prefix = root / "witness.movie"
        prefix.write_bytes(b"".join(movie[: end - 1]))
        cap = status["recording_capability"]
        assert set(classes) <= {c["id"] for c in cap["event_classes"]}
        params = dict(
            origin="reset_release",
            frames=end - start,
            warmup_frames=start - 1,
            input_path=str(prefix),
            require_repeatable=True,
            event_classes=classes,
            output_root=str(root),
            terminal_state_profile="snes_ppu",
            limits=dict(max_host_ms=cap["limits"]["max_host_ms"]),
        )
        plan = dict(
            server_build=status["server_build"],
            launch_id=status["runtime_instance"]["launch_id"],
            revision=cap["revision"],
            movie=digest(prefix),
            media=digest(args.rom),
            request=params,
        )
        write_json(root / "plan.json", plan)
        record = control.tool(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=params,
            ),
            timeout=300,
        )
        write_json(root / "record.json", record)
    assert record["integrity"] == "complete" and record["dropped"] == 0
    pin = record["manifest_sha256"]
    bundle = Path(record["bundle_path"])
    assert digest(bundle / "manifest.json") == pin
    m = json.loads((bundle / "manifest.json").read_bytes())
    runtime, scope, terminal = m["runtime"], m["scope"], m["terminal"]
    assert runtime["launch_id"] == plan["launch_id"]
    assert runtime["adapter_build"] == runtime["server_build"] == plan["server_build"]
    assert runtime["execution_profile"]["id"] == "mesen_snes_repeatable"
    assert runtime["runtime_components_sha256"] == campaign["runtime_components_sha256"]
    assert runtime["content"]["sha256"] == plan["media"] == campaign["media_sha256"]
    assert scope["origin"] == "reset_release" and (scope["f_start"], scope["f_end"]) == (start, end)
    assert scope["event_order"] == "guest_emission"
    assert [c["id"] for c in m["request"]["event_classes"]] == classes
    assert (
        terminal["execution_outcome"] == "target_reached" and terminal["final_execution_state"] == "frozen"
    )
    assert all(c["armed"] and not c["dropped"] for c in terminal["event_classes"])
    assert digest(bundle / "input.movie") == m["request"]["input_movie"]["sha256"] == plan["movie"]
    for member in m["members"]:
        assert digest(bundle / member["path"]) == member["sha256"]
    (member,) = [x for x in m["members"] if x["role"] == "events"]
    cpu, entries = instructions(bundle / member["path"], record["events"])
    return plan["launch_id"], pin, cpu, entries


def instructions(path, expected_events):
    cpu, entries = [], {}
    count = 0
    with path.open("rb") as stream:
        for line in stream:
            event = json.loads(line)
            assert event["sequence"] == count
            count += 1
            if event["class"] == "snes_cpu_instruction":
                cpu.append(event)
            elif event["class"] == "snes_content_read" or (
                event["class"] == "snes_interrupt_delivery" and event["payload"]["nmi"]
            ):
                entries.setdefault(event["frame"], []).append((len(cpu), event))
    assert count == expected_events
    return cpu, entries


def single_nmi(entries, frame):
    hits = entries.get(frame, [])
    assert len(hits) == 1, f"expected one NMI in write frame {frame}, found {len(hits)}"
    return hits[0]


def windows(frames):
    # Group up to four adjacent write frames, with a frame of context on each side.
    group = []
    for frame in sorted(set(frames)):
        if group and frame - group[0] >= 4:
            yield group
            group = []
        group.append(frame)
    if group:
        yield group


def compare(before, after, instructions, entry):
    write = before["byte"]["steps"][0]
    for key in ("byte_offset", "reads", "byte_value"):
        assert before[key] == after[key]
    for key, value in before["first_use"].items():
        if key != "ordinal":
            assert after["first_use"][key] == value
    byte = after["byte"]
    assert byte["prg_offset"] is not None and byte["unresolved"] is None
    steps = byte["steps"]
    assert steps[0]["kind"] == "rom"
    (stop,) = [
        i for i, s in enumerate(steps) if s["kind"] == "wram_write" and s["master"] == write["master"]
    ]
    assert all(steps[stop][k] == v for k, v in write.items() if k != "ordinal")
    pull_at = max(i for i, s in enumerate(steps[:stop]) if s.get("stack_access") == "pull_a")
    push, pull = steps[pull_at - 1 : pull_at + 1]
    assert push["stack_access"] == "push_a" and push["opcode"] == 0x48 and pull["opcode"] == 0x68
    assert push["lane"] == pull["lane"] == "low"
    assert push["offset"] == pull["offset"] == push["bus_address"] == pull["bus_address"]
    assert push["value"] == pull["value"] == write["value"]
    load_at = max(i for i, s in enumerate(steps[: pull_at - 1]) if s["kind"] in ("rom", "wram"))
    (rti,) = [s for s in steps[pull_at:stop] if s.get("opcode") == 0x40 and s["kind"] == "preserve_a"]
    # CPU callbacks carry the pre-dispatch state. Align clocks and dispatch distances
    # independently for every displayed instruction between load and store.
    index, interrupt = entry
    delivery = interrupt["payload"]
    ticks = [e["clock"]["tick"] for e in instructions]
    store_at = bisect_left(ticks, write["master"]) - 1

    def align(row):
        i = store_at + row["dispatch_ordinal"] - write["dispatch_ordinal"]
        assert 0 <= i < len(instructions) - 1 and ticks[i] <= row["master"] <= ticks[i + 1]
        ins = instructions[i]["payload"]
        assert (ins["pc"], ins["opcode"]) == (row["pc"], row["opcode"])
        if row["kind"] == "preserve_a":
            assert ins["a"] == row["accumulator_before"]
        return i, ins

    for s in steps[load_at : stop + 1]:
        align(s)
    origin, _ = align(steps[load_at])
    pi, ph = align(push)
    li, pl = align(pull)
    ri, _ = align(rti)
    assert origin < index < pi < li < ri < store_at
    assert ticks[index - 1] <= interrupt["clock"]["tick"] <= ticks[index]
    assert instructions[index]["payload"]["pc"] == delivery["handler_pc"]
    assert instructions[ri + 1]["payload"]["pc"] == delivery["interrupted_pc"]
    assert (ph["ps"] & 32) == (pl["ps"] & 32) == 0
    assert ph["sp"] - 1 == pl["sp"] + 1 == push["offset"]
    assert ph["a"] & 255 == push["value"] == instructions[li + 1]["payload"]["a"] & 255
    return dict(
        address=after["byte_offset"],
        frame=after["first_use"]["frame"],
        write_frame=write["frame"],
        pc=write["pc"],
        interrupted_pc=delivery["interrupted_pc"],
        stack_offset=push["offset"],
        prg_offset=byte["prg_offset"],
        push_pc=ph["pc"],
        pull_pc=pl["pc"],
        rti_pc=rti["pc"],
    )


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("rom", "accumulator", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    later = parser.add_mutually_exclusive_group(required=True)
    later.add_argument("--stack", type=Path)
    later.add_argument("--index-steps", type=Path)
    later.add_argument("--immediate", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    parser.add_argument("--expect-addresses", type=int, choices=range(1, 17), required=True)
    args = parser.parse_args()
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    args.output.mkdir(mode=0o700, parents=True)

    def replay(root, block, *opts):
        return projection["replay"](
            args.bin / "emucap", root, args.rom, block, "--reader", "mode7_chr", "--examples", "16", *opts
        )

    prior = replay(args.accumulator, projection["CPU"], "--example-gap", "no_adjacent_load")
    root, block = next(
        (path, projection[name])
        for path, name in ((args.stack, "STACK"), (args.index_steps, "INDEX"), (args.immediate, "IMMEDIATE"))
        if path
    )
    stack = replay(root, block)
    write_json(args.output / "former.json", prior)
    write_json(args.output / "stack.json", stack)
    for key in (
        "input_movie_sha256",
        "media_sha256",
        "f_start",
        "f_end",
        "opening",
        "terminal_snapshots",
        "renderer_reads",
    ):
        assert stack[key] == prior[key], key
    assert all(v == prior["closing"][k] for k, v in stack["closing"].items() if k != "ordinal")
    seen = {stack["launch_id"], prior["launch_id"]}
    assert len(seen) == 2 and stack["media_sha256"] == digest(args.rom)
    movie = (root / "input.movie").read_bytes().splitlines(True)
    assert stack["f_start"] == 1 and len(movie) == stack["f_end"] - 1

    old = prior["result"]["readers"]["mode7_chr"]
    new = stack["result"]["readers"]["mode7_chr"]
    assert new["via_wram"] == new["reads"] == old["reads"]
    assert old["unresolved_byte_reads"] == {"no_adjacent_load": old["unresolved"]}
    cases = {e["byte_offset"]: e for e in reversed(old["examples"])}
    assert (
        len(cases)
        == old["distinct_byte_addresses"] - old["distinct_bytes_via_wram"]
        == args.expect_addresses
    )
    pairs = {}
    for addr, example in sorted(cases.items()):
        write = example["byte"]["steps"][0]
        assert write["kind"] == "wram_write" and example["byte"]["unresolved"] == "no_adjacent_load"
        use = example["first_use"]
        result = replay(
            root,
            block,
            "--frame",
            str(use["frame"]),
            "--address",
            str(addr),
            "--require-wram",
        )
        assert result["manifest_chain_sha256"] == stack["manifest_chain_sha256"]
        write_json(args.output / f"read-{addr}.json", result)
        (hit,) = [
            e
            for e in result["result"]["readers"]["mode7_chr"]["examples"]
            if e["first_use"]["master"] == use["master"]
        ]
        pairs.setdefault(write["frame"], []).append((example, hit))

    verified = []
    for group in windows(pairs):
        start, end = group[0] - 1, group[-1] + 2
        assert 1 <= start < end <= stack["f_end"]
        launch, pin, cpu, entries = collect(args, args.output / f"nmi-{start}", stack, movie, start, end)
        assert launch not in seen
        seen.add(launch)
        for frame in group:
            entry = single_nmi(entries, frame)
            for a, b in pairs[frame]:
                case = compare(a, b, cpu, entry)
                verified.append(dict(case, witness=pin))
        print(json.dumps(dict(start=start, end=end, pin=pin, addresses=len(verified))), flush=True)
    assert len(verified) == args.expect_addresses
    write_json(
        args.output / "passed.json",
        dict(
            cases=verified,
            launches=len(seen),
            prior=prior["manifest_chain_sha256"],
            stack=stack["manifest_chain_sha256"],
        ),
    )


if __name__ == "__main__":
    main()
