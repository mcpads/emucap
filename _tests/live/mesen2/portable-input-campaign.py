#!/usr/bin/env python3
"""Compare two one-frame CPU/input archives to a two-frame archive from a fresh launch."""
import argparse
from contextlib import ExitStack
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess

fixture = importlib.import_module("gb-p1-recording")
write_index = importlib.import_module("snes-poll-campaign").write_index


def verify(system, header, out, shared_entry_save, *, repeatable=False, binary=None, native_context=False,
           bin_dir=fixture.ROOT / "target/release"):
    if repeatable and shared_entry_save:
        raise ValueError("a cold launch cannot load a shared entry save")
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    rom = out / ("campaign." + system)
    gb = system in ("gb", "gbc")
    (fixture.cartridge if gb else fixture.guests.fixture)(system, rom, header)
    cpu, base, bus, _, selectors = fixture.GB if gb else fixture.guests.PROFILES[system]
    cpu_classes = ["frame_boundary", cpu, "mesen_instruction_counter_fence", "frame_completed"]
    prefix = base if system == "nes" else base + "_read"
    joint = cpu_classes + [prefix + "_with_cpu", prefix + "_fence"]
    if native_context:
        joint.append(fixture.CONTEXT)
    cli = bin_dir / "emucap"
    gb_boot = []
    gb_initial = []
    launch_ids = set()
    if repeatable:
        name = "gb" if gb else "sms"
        raw = (fixture.ROOT / f"adapters/mesen2/{name}-repeatable-profile.json").read_bytes()
        profile = json.loads(raw)
        conditions = hashlib.sha256(raw).hexdigest()
        identity = {"id": profile["profile"], "conditions_sha256": conditions}

    def record(debug, folder, classes, frames, origin="next_frame_boundary"):
        # The CGB boot ROM executes over 77,000 instructions before its first frame.
        limits = {"max_host_ms": 180000} if gb and origin == "launch_first_instruction" else {}
        ref = debug("record_window", origin=origin, frames=frames, event_classes=classes,
                    output_root=str(folder), limits=limits,
                    require_repeatable=repeatable and (gb or origin == "next_frame_boundary"))
        assert ref["integrity"] == "complete", ref
        manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_bytes())
        if repeatable:
            assert manifest["runtime"]["execution_profile"] == identity
        scope = manifest["scope"]
        return dict(ref, origin=scope["origin"], f_start=scope["f_start"], f_end=scope["f_end"])

    state_path = out / "entry.mss"
    entry_digest = None

    def open_guest(stack, folder):
        nonlocal entry_digest
        folder.mkdir(mode=0o700)
        env = dict(os.environ, EMUCAP_REPO_ROOT=str(fixture.ROOT), EMUCAP_PORT=str(fixture.free_port()),
                   EMUCAP_EMU_HOME=str(folder / "home"), EMUCAP_TRACK_ROOT=str(folder / "track"))
        env.pop("MESEN_BIN", None)
        if binary:
            env["MESEN_BIN"] = str(binary.resolve())
        w = fixture.Witness(folder, env, bin_dir / "emucap-mcp")
        stack.callback(w.process.close)
        w.process.initialize()
        bootstrap = w.call("bootstrap")
        target = "gamegear" if system in ("gg", "sms") else system
        plan = w.call("launch_plan", {"system": target, "content_path": str(rom)})
        assert plan["ready_to_launch"] and plan["adapter"] == "mesen2"
        launch = w.launch_frozen(target, rom,
                                execution_profile="repeatable" if repeatable else None)
        stack.callback(w.call, "stop", {"launch_id": launch["launch_id"]})
        assert launch["launch_id"] not in launch_ids
        launch_ids.add(launch["launch_id"])
        if shared_entry_save:
            if entry_digest is None:
                w.call("save_state", dict(path=str(state_path)))
                entry_digest = hashlib.sha256(state_path.read_bytes()).hexdigest()
            assert hashlib.sha256(state_path.read_bytes()).hexdigest() == entry_digest
            w.call("load_state", dict(path=str(state_path)))
            assert hashlib.sha256(state_path.read_bytes()).hexdigest() == entry_digest
            (folder / "entry-sha256.txt").write_text(entry_digest + "\n")
        if not repeatable:
            fixture.stop_at_cartridge(w, system, bus)
        status = w.call("status")
        assert status["runtime_instance"]["launch_id"] == launch["launch_id"]
        assert bootstrap["server_build"] == status["server_build"] == status["emulator_build"]
        revision = status["capability_revision"]
        if repeatable:
            assert launch["execution_profile"] == status["runtime_instance"]["execution_profile"] == identity
            live = dict(status["recording_capability"]["repeatability"])
            assert not live.pop("requires_input_movie", False)
            assert live == {"profile": identity["id"], "origins": profile["recording_origins"],
                            "conditions_sha256": conditions}
        if repeatable and gb:
            # Each guest starts at its own boot instruction. No save is loaded or shared.
            cpu_start = status["processor_observation"]
            assert (cpu_start["pc"], cpu_start["clock"]["value"], cpu_start["instruction_ordinal"]) == (0, 10, 1)
            state = folder / "power-on.mss"
            w.call("save_state", dict(path=str(state)))
            gb_initial.append(hashlib.sha256(state.read_bytes()).hexdigest())
        elif repeatable:
            # SMS and GG restrict repeatability to full frame boundaries.
            failed = w.call("debug", dict(operation="record_window", known_capability_revision=revision,
                arguments=dict(origin="launch_first_instruction", frames=1, event_classes=cpu_classes,
                               output_root=str(folder), require_repeatable=True)), error=True)
            assert "repeatable" in str(failed)

        def debug(op, **arguments):
            return w.call("debug", dict(operation=op, arguments=arguments, known_capability_revision=revision))

        if repeatable:
            first = record(debug, folder, cpu_classes, 1, origin="launch_first_instruction")
            write_index(folder / "entry.jsonl", [first])
            if gb:
                # Cross the built-in boot animation at native frame halts. The IRQ stream
                # checks counts and timing through frame 90 without logging each opcode.
                irq = ["frame_boundary", "gb_sm83_irq_block", "gb_sm83_irq_fence", "frame_completed"]
                boot = record(debug, folder, irq, 89)
                assert boot["f_start"] == first["f_end"] == 1 and boot["f_end"] == 90
                verified = json.loads(subprocess.check_output([
                    cli, "verify-gb-irq", boot["bundle_path"], "--manifest-sha256", boot["manifest_sha256"]]))
                assert len(verified["frames"]) == 89
                gb_boot.append(verified["frames"])
                return debug, folder, boot["f_end"]
        else:
            w.call("resume")
            first = record(debug, folder, cpu_classes, 1)
        return debug, folder, first["f_end"]

    with ExitStack() as stack:
        sessions = [open_guest(stack, out / name) for name in ("split", "continuous")]
        if repeatable and gb:
            assert gb_initial[0] == gb_initial[1] and gb_boot[0] == gb_boot[1]
            (out / "power-on.sha256").write_text(gb_initial[0] + "\n")
        target = max(start for _, _, start in sessions)
        if repeatable:
            assert all(start == target for _, _, start in sessions), sessions
        indices = []
        for (debug, folder, start), partitions in zip(sessions, ((1, 1), (2,)), strict=True):
            # A launch may reach its first parked frame at a different elapsed host time.
            for _ in range(target - start):
                padding = record(debug, folder, cpu_classes, 1)
                assert padding["f_start"] == start and padding["f_end"] == start + 1
                start = padding["f_end"]
            assert start == target
            cursor = debug("read_input_polls")["last_sequence"]
            neutral = record(debug, folder, joint, 1)
            if repeatable:
                write_index(folder / "neutral.jsonl", [neutral])
            page = debug("read_input_polls", after_sequence=cursor)
            assert page["dropped_before_cursor"] == 0
            assert [e["selector"] for e in page["entries"]] == selectors
            plans = []
            for trial in (1, 2):
                plan = []
                for i, row in enumerate(page["entries"]):
                    mask = row["replay_mask"]
                    pattern = 0x55 if (i + trial) % 2 else 0xaa
                    word = (row["native_word"] & ~mask) | (pattern & mask)
                    plan.append(dict(selector=row["selector"], controller_word=word))
                plans.append(plan)
            refs = []
            offset = 0
            for frames in partitions:
                entries = [entry for chunk in plans[offset:offset+frames] for entry in chunk]
                cursor = debug("read_input_polls", limit=1)
                debug("queue_input_poll_replay", **fixture.polls.replay_request(system, cursor, entries))
                ref = record(debug, folder, joint, frames)
                assert ref["f_start"] == neutral["f_end"] + offset
                plan_file = folder / ("plan-" + str(offset) + ".json")
                plan_file.write_text(json.dumps(entries))
                receipt = json.loads(subprocess.check_output([cli, "verify-controller-polls", ref["bundle_path"],
                    "--manifest-sha256", ref["manifest_sha256"], "--expected-replay", plan_file]))
                assert receipt["polls"] == receipt["replayed"] == len(entries)
                refs.append(ref)
                offset += frames
            indices.append(write_index(folder / "campaign.jsonl", refs))
    if repeatable:
        for stage in ("entry", "neutral"):
            pair = [out / side / (stage + ".jsonl") for side in ("split", "continuous")]
            checked = subprocess.check_output([cli, "compare-instruction-campaigns", *pair])
            (out / (stage + "-comparison.json")).write_bytes(checked)
    comparison = json.loads(subprocess.check_output([cli, "compare-instruction-campaigns", *indices]))
    first, second = comparison["first"], comparison["second"]
    assert first["windows"] == 2 and second["windows"] == 1
    assert first["controller_polls"]["replayed"] == first["controller_polls"]["polls"] == 2 * len(selectors)
    (out / "comparison.json").write_text(json.dumps(comparison, indent=2) + "\n")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions to run the witness")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=("gb", "gbc", *fixture.guests.PROFILES), required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--header", type=Path)
    parser.add_argument("--native-context", action="store_true")
    parser.add_argument("--shared-entry-save", action="store_true",
                        help="restore the same first-instruction save in both launches")
    parser.add_argument("--repeatable", action="store_true", help="independent cold starts using the selected system profile")
    parser.add_argument("--bin", type=Path, default=fixture.ROOT / "target/release")
    parser.add_argument("--binary", type=Path, help="test an explicit Mesen candidate")
    args = parser.parse_args()
    if args.repeatable and (args.system not in ("gg", "sms", "gb", "gbc") or args.shared_entry_save):
        parser.error("--repeatable requires two cold GB, GBC, GG or SMS launches")
    if args.system in ("gb", "gbc", "gba") and args.header is None:
        parser.error("this cartridge format requires a bootable header")
    if args.native_context and args.system == "nes":
        parser.error("NES records the native context directly in its latch")
    verify(args.system, args.header, args.output.resolve(), args.shared_entry_save,
           repeatable=args.repeatable, binary=args.binary, native_context=args.native_context, bin_dir=args.bin)
