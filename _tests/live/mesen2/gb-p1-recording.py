#!/usr/bin/env python3
"""Verify portable Mesen guest controller reads against the surrounding native CPU dispatches."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

guests = importlib.import_module("portable-input-guests")
polls = importlib.import_module("controller-polls")
CONTEXT = "mesen_controller_poll_context"
GB = ("gb_sm83_dispatch", "gb_p1", "gameboyMemory", 0xc010, [0xff10, 0xff20])


def cartridge(system, path, header):
    polls.cartridge(system, path, header)
    rom = bytearray(path.read_bytes())
    rom[0x143] = 0xc0 if system == "gbc" else 0
    rom[0x147:0x14a] = bytes(3)  # 32 KiB plain ROM
    # Probe CGB WRAM bank register, then read buttons and directions once per VBlank.
    init = bytes.fromhex("f3 3e02 e070 f070 ea12c0")
    wait = bytes.fromhex("f044 fe90 38fa")
    read = bytes.fromhex("3e10 e000 f000 ea10c0 3e20 e000 f000 ea11c0")
    leave = bytes.fromhex("f044 fe90 30fa")
    body = wait + read + leave
    code = init + body + bytes([0x18, (-len(body)-2) & 0xff])
    rom[0x150:0x150 + len(code)] = code
    rom[0x14d] = (-sum(rom[0x134:0x14d]) - 25) & 0xff
    rom[0x14e:0x150] = bytes(2)
    rom[0x14e:0x150] = (sum(rom) & 0xffff).to_bytes(2, "big")
    path.write_bytes(rom)


def stop_at_cartridge(w, system, bus):
    entry = 0x150 if system in ("gb", "gbc") else (0x080000c0 if system == "gba" else None)
    if entry:
        w.call("set_breakpoint", dict(kind="exec", memory_type=bus, start=entry, end=entry, pause_on_hit=True))
        w.call("step", dict(unit="frames", count=500))
        assert any(e.get("pc") == entry for e in w.call("poll_events")["events"])
        w.call("clear_all_breakpoints")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=("gb", "gbc", *guests.PROFILES), required=True)
    parser.add_argument("--header", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release",
                        help="directory containing the paired emucap and emucap-mcp binaries")
    parser.add_argument("--native-context", action="store_true")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / ("poll." + args.system)
    gb = args.system in ("gb", "gbc")
    if (gb or args.system == "gba") and args.header is None:
        parser.error("--header is required for this cartridge format")
    (cartridge if gb else guests.fixture)(args.system, rom, args.header)
    cpu_class, base, bus, ram, selectors = GB if gb else guests.PROFILES[args.system]
    cpu_classes = ["frame_boundary", cpu_class, "mesen_instruction_counter_fence", "frame_completed"]
    prefix = base if args.system == "nes" else base + "_read"
    sample, fence = prefix + "_with_cpu", prefix + "_fence"
    joint = cpu_classes + [sample, fence]
    if args.native_context:
        if args.system == "nes":
            parser.error("NES records the native context directly in its latch")
        joint.append(CONTEXT)
    launch_system = "gamegear" if args.system in ("gg", "sms") else args.system
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(out / "home"))
    env.pop("MESEN_BIN", None)
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen(launch_system, rom)
        stop_at_cartridge(w, args.system, bus)
        status = w.call("status")

        def debug(op, **arguments):
            return w.call("debug", dict(operation=op, arguments=arguments,
                                        known_capability_revision=status["capability_revision"]))

        def record(classes):
            return debug("record_window", origin="next_frame_boundary", frames=1,
                         event_classes=classes, output_root=str(out))

        def verify(ref, expected=None):
            cmd = [args.bin / "emucap", "verify-controller-polls", ref["bundle_path"],
                   "--manifest-sha256", ref["manifest_sha256"]]
            if expected:
                cmd += ["--expected-replay", expected]
            return subprocess.run(cmd, capture_output=True)

        w.call("resume")
        assert record(cpu_classes)["integrity"] == "complete"
        results = []
        expected_paths = []
        neutral = []
        for trial in range(3):
            words = None
            if trial:
                masks = {0: 0x80} if args.system == "gg" else {}
                words = [value ^ masks.get(sel, 1 << ((i + trial) % 2)) for i, (value, sel) in enumerate(zip(neutral, selectors))]

            expected = None
            if words:
                cursor = debug("read_input_polls")
                plan = [dict(selector=selector, controller_word=word)
                        for selector, word in zip(selectors, words)]
                expected = out / f"plan-{trial}.json"
                expected_paths.append(expected)
                expected.write_text(json.dumps(plan))
                debug("queue_input_poll_replay", **polls.replay_request(args.system, cursor, plan))
            ref = record(joint)
            assert ref["integrity"] == "complete", ref
            check = verify(ref, expected)
            assert check.returncode == 0, check.stderr
            receipt = json.loads(check.stdout)
            assert receipt["polls"] == len(selectors) and receipt["replayed"] == (len(selectors) if words else 0), receipt
            actual = list(bytes.fromhex(w.call("read_memory", dict(memory_type=bus, address=ram,
                                                                    length=len(selectors) + int(gb)))["hex"]))
            if not trial:
                neutral = actual[:len(selectors)]
            assert actual[:len(selectors)] == (words or neutral), actual
            if gb:
                assert neutral == [0xdf, 0xef] and actual[2] == (0xfa if args.system == "gbc" else 0xff), actual
            events = [json.loads(line) for p in sorted((Path(ref["bundle_path"])/"events").glob("*.ndjson"))
                      for line in p.read_bytes().splitlines()]
            if not gb:
                guests.verify_reads(args.system, rom, events, receipt, words or neutral)
            else:
                cpu = None
                pending = None
                seen = []
                for row in events:
                    payload = row["payload"]
                    if row["class"] == "gb_p1_read_with_cpu":
                        assert not pending and cpu["opcode_prefix"] == 0xf0
                        pc = cpu["pc"]
                        assert rom.read_bytes()[pc:pc+2] == bytes.fromhex("f000")
                        pending = payload
                    elif row["class"] == "gb_sm83_dispatch":
                        cpu = payload
                        if pending:
                            assert cpu["opcode_prefix"] == 0xea and cpu["a"] == pending["applied_word"]
                            assert cpu["ordinal"] + receipt["first_cpu_ordinal"] == pending["next_cpu_ordinal"]
                            seen.append(pending["selector"])
                            pending = None
                assert seen == [0xff10, 0xff20] and pending is None
            native_counts = []
            if status["input_poll_capability"].get("native_poll_context"):
                page = debug("read_input_polls", after_sequence=receipt["opening_native_count"], limit=len(selectors))
                archived = [e for e in events if e["class"] == sample]
                assert page["dropped_before_cursor"] == 0 and len(page["entries"]) == len(archived) == len(selectors)
                if args.native_context:
                    assert receipt["poll_context"]["debugger_generation"] == page["entries"][0]["debugger_generation"]
                    contexts = [event for event in events if event["class"] == CONTEXT]
                    assert len(contexts) == len(archived)
                    for native, context, event in zip(page["entries"], contexts, archived):
                        assert context["sequence"] + 1 == event["sequence"]
                        assert context["frame"] == event["frame"] and context["clock"]["tick"] == native["clock"]
                        assert context["payload"] == dict(
                            ordinal=native["sequence"], epoch=native["clock_epoch"], native_word=native["native_word"],
                            replay_mask=native["replay_mask"], debugger_generation=native["debugger_generation"],
                            main_cpu_boundary_count=native["main_cpu_boundary_count"])
                for native, event in zip(page["entries"], archived):
                    payload = event["payload"]
                    assert native["main_cpu_boundary_count"] == payload["next_cpu_ordinal"]
                    assert (native["sequence"], native["selector"], native["controller_word"], native["clock"]) == (
                        payload["ordinal"], payload["selector"], payload["applied_word"], event["clock"]["tick"])
                    native_counts.append(native["main_cpu_boundary_count"])
            results.append(dict(ref=ref, receipt=receipt, guest_bytes=actual, native_cpu_counts=native_counts))
        assert verify(results[-1]["ref"], expected_paths[0]).returncode
        forge = importlib.import_module("snes-poll-recording").change_poll_counter
        for field, event_class, reason in (("next_cpu_ordinal", sample, b"CPU coordinate differs"),
                                           ("cpu_tick", fence, b"input and CPU fence clocks differ")):
            failed = verify(forge(out, results[-1]["ref"], field, (event_class,)))
            assert failed.returncode and reason in failed.stderr, failed.stderr
        if args.native_context:
            for field in ("replay_mask", "main_cpu_boundary_count", "debugger_generation"):
                failed = verify(forge(out, results[-1]["ref"], field, (CONTEXT,)))
                assert failed.returncode, (field, failed.stdout)
            # Unreplayed reads must match the native word, including editable bits.
            assert verify(forge(out, results[0]["ref"], "native_word", (CONTEXT,), xor_mask=1)).returncode
            # Change only a protected native bit while keeping the replayed word and every counter intact.
            index = 1 if args.system == "gba" else 0
            expected_mask = {"gb": 15, "gbc": 15, "gba": 3, "gg": 128, "sms": 63}[args.system]
            protected = (~expected_mask & 255) & -(~expected_mask & 255)
            forged = forge(out / "protected", results[-1]["ref"], "native_word", (CONTEXT,),
                           occurrence=index, xor_mask=protected)
            assert verify(forged).returncode
        refs = [dict(run["ref"], origin="next_frame_boundary", f_start=run["receipt"]["f_start"],
                     f_end=run["receipt"]["f_end"]) for run in results]
        index = importlib.import_module("snes-poll-campaign").write_index(out / "campaign.jsonl", refs)
        campaign = json.loads(subprocess.check_output([args.bin / "emucap", "verify-instruction-campaign", index]))
        assert campaign["controller_polls"]["polls"] == len(selectors)*3 and campaign["controller_polls"]["replayed"] == len(selectors)*2
        # One supplied entry cannot cover the two native reads of the target frame.
        seq = debug("read_input_polls")
        one_entry = [dict(selector=selectors[0], controller_word=neutral[0])]
        debug("queue_input_poll_replay", **polls.replay_request(args.system, seq, one_entry))
        short = record(joint)
        assert short["integrity"] != "complete" and verify(short).returncode
        assert debug("read_input_polls")["replay_remaining"] == 0
        (out / "result.json").write_text(json.dumps(dict(system=args.system, rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
                                                          runs=results, campaign=campaign, short_plan=short), indent=2) + "\n")
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
