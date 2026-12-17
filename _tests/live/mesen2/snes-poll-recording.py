#!/usr/bin/env python3
"""Record and verify two distinct, guest-visible SNES port-zero latches in one frame."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def fixture(path):
    importlib.import_module("controller-polls").cartridge("snes", path, None)
    rom = bytearray(path.read_bytes())
    # Emulation-mode NMI, software strobe only. Two serial reads per VBlank.
    rom[:64] = bytes(64)
    reset = bytes.fromhex("78 d8 a980 8d0042 cb 80fd")
    rom[: len(reset)] = reset
    nmi = bytearray()
    for destination in (0x10, 0x11):
        nmi.extend(
            bytes.fromhex("a9018d1640a9008d1640ad1640290185") + bytes([destination])
        )
    nmi.append(0x40)
    rom[0x100 : 0x100 + len(nmi)] = nmi
    rom[0x7FFA:0x7FFC] = (0x8100).to_bytes(2, "little")
    rom[0x7FDC:0x7FE0] = bytes.fromhex("ffff0000")
    checksum = sum(rom) & 0xFFFF
    rom[0x7FDC:0x7FE0] = (checksum ^ 65535).to_bytes(2, "little") + checksum.to_bytes(
        2, "little"
    )
    path.write_bytes(rom)


def change_poll_counter(root, ref, field="ordinal", classes=("snes_controller_poll", "snes_controller_poll_with_cpu"),
                        *, occurrence=0, xor_mask=None):
    source = Path(ref["bundle_path"])
    bundle = root / ("forged-" + field) / source.name
    shutil.copytree(source, bundle)
    manifest_path = bundle / "manifest.json"
    manifest = json.loads(manifest_path.read_bytes())
    member = next(item for item in manifest["members"] if item["role"] == "events")
    stream = bundle / member["path"]
    lines = stream.read_bytes().splitlines(keepends=True)
    for index, line in enumerate(lines):
        event = json.loads(line)
        if event["class"] in classes:
            if occurrence:
                occurrence -= 1
                continue
            original = event["payload"][field]
            event["payload"][field] = original + 1 if xor_mask is None else original ^ xor_mask
            lines[index] = (json.dumps(event, separators=(",", ":")) + "\n").encode()
            break
    else:
        raise AssertionError(f"missing target event for {field}")
    data = b"".join(lines)
    stream.write_bytes(data)
    member["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    manifest_path.write_bytes(raw)
    return {
        "bundle_path": str(bundle),
        "manifest_sha256": hashlib.sha256(raw).hexdigest(),
    }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--repeatable", action="store_true")
    p.add_argument("--with-cpu", action="store_true")
    a = p.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / "poll.sfc"
    fixture(rom)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=os.getenv("EMUCAP_REPO_ROOT", str(ROOT)),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if a.binary:
        env["MESEN_BIN"] = str(a.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(out, env)
    launch = None

    def debug(op, args):
        cap = w.call("status")["capability_revision"]
        return w.call(
            "debug", dict(operation=op, known_capability_revision=cap, arguments=args)
        )

    pair = [
        "frame_boundary",
        "snes_controller_poll",
        "snes_controller_poll_fence",
        "frame_completed",
    ]

    if a.with_cpu:
        pair = ["frame_boundary", "snes_cpu_dispatch", "snes_instruction_counter_fence",
                "snes_controller_poll_with_cpu", "snes_controller_poll_fence", "frame_completed"]

    def record(origin, classes):
        return debug(
            "record_window",
            dict(origin=origin, event_classes=classes, frames=1, output_root=str(out)),
        )

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen(
            "snes", rom, execution_profile="repeatable" if a.repeatable else None
        )
        align = record(
            "reset_release",
            [
                "frame_boundary",
                "snes_cpu_dispatch",
                "snes_instruction_counter_fence",
                "frame_completed",
            ],
        )
        assert align["integrity"] == "complete", align
        baseline = record("next_frame_boundary", pair)
        assert baseline["integrity"] == "complete", baseline
        results = []
        for bits in ((1, 0), (0, 1)):
            seq = debug("read_input_polls", {})
            plan = [dict(selector=0x4016, controller_word=v) for v in bits]
            expected = out / ("replay-" + str(bits[0]) + ".json")
            expected.write_text(json.dumps(plan))
            debug(
                "queue_input_poll_replay",
                dict(
                    generation=seq["generation"],
                    clock_epoch=seq["clock_epoch"],
                    after_sequence=seq["last_sequence"],
                    entries=plan,
                ),
            )
            ref = record("next_frame_boundary", pair)
            assert ref["integrity"] == "complete", ref
            receipt = json.loads(
                subprocess.check_output(
                    [
                        ROOT / "target/release/emucap",
                        "verify-snes-controller-polls",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                        "--expected-replay",
                        expected,
                    ]
                )
            )
            assert receipt["polls"] == receipt["replayed"] == 2
            memory = w.call(
                "read_memory", dict(memory_type="snesMemory", address=0x10, length=2)
            )
            assert bytes.fromhex(memory["hex"]) == bytes(bits), memory
            results.append(dict(ref=ref, receipt=receipt, ram=memory["hex"]))

        def check(ref, expected=None):
            command = [
                ROOT / "target/release/emucap",
                "verify-snes-controller-polls",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
            if expected:
                command += ["--expected-replay", expected]
            return subprocess.run(command, capture_output=True)

        assert json.loads(check(baseline).stdout)["replayed"] == 0
        assert check(results[0]["ref"], out / "replay-0.json").returncode
        forged = check(change_poll_counter(out, results[0]["ref"]))
        assert (
            forged.returncode
            and b"poll count, selector or applied bits differ" in forged.stderr
        ), forged.stderr
        if a.with_cpu:
            changed_cpu = check(change_poll_counter(out, results[0]["ref"], "next_cpu_ordinal"))
            assert changed_cpu.returncode and b"latch CPU coordinate differs" in changed_cpu.stderr, changed_cpu.stderr
            events_dir = Path(results[0]["ref"]["bundle_path"]) / "events"
            rows = [json.loads(line) for path in sorted(events_dir.glob("*.ndjson")) for line in path.read_bytes().splitlines()]
            previous = None
            latch_instructions = []
            for row in rows:
                if row["class"] == "snes_cpu_dispatch":
                    previous = row
                if row["class"] == "snes_controller_poll_with_cpu":
                    assert previous and previous["payload"]["opcode"] == 0x8d
                    offset = previous["payload"]["pc"] & 0x7fff
                    assert rom.read_bytes()[offset:offset+3] == bytes.fromhex("8d1640")
                    latch_instructions.append(previous["payload"]["pc"])
            assert len(set(latch_instructions)) == 2
        failures = []
        for words in [
            [(0x4017, 1), (0x4016, 0)],
            [(0x4016, 1)],
            [(0x4016, 1), (0x4016, 0), (0x4016, 0)],
        ]:
            if a.with_cpu and failures:
                # Detecting a bad latch before the next opcode can stop mid-frame.
                align = record("reset_release", ["frame_boundary", "snes_cpu_dispatch",
                               "snes_instruction_counter_fence", "frame_completed"])
                assert align["integrity"] == "complete"
            seq = debug("read_input_polls", {})
            debug(
                "queue_input_poll_replay",
                dict(
                    generation=seq["generation"],
                    clock_epoch=seq["clock_epoch"],
                    after_sequence=seq["last_sequence"],
                    entries=[dict(selector=i, controller_word=v) for i, v in words],
                ),
            )
            ref = record("next_frame_boundary", pair)
            assert ref["integrity"] != "complete" and check(ref).returncode, ref
            assert debug("read_input_polls", {})["replay_remaining"] == 0
            failures.append(ref)
        w.call("stop", dict(launch_id=launch["launch_id"]))
        launch = None
        busy = out / "dense.sfc"
        importlib.import_module("controller-polls").cartridge("snes", busy, None)
        launch = w.launch_frozen(
            "snes", busy, execution_profile="repeatable" if a.repeatable else None
        )
        align = record(
            "reset_release",
            [
                "frame_boundary",
                "snes_cpu_dispatch",
                "snes_instruction_counter_fence",
                "frame_completed",
            ],
        )
        assert align["integrity"] == "complete", align
        dense = record("next_frame_boundary", pair)
        if a.with_cpu:
            assert dense["integrity"] == "complete", dense
            verified = json.loads(check(dense).stdout)
            assert verified["polls"] > 1024 and verified["instruction_trace"]["instruction_records"] > verified["polls"]
        else:
            assert dense["integrity"] != "complete" and check(dense).returncode, dense
        raw = debug("read_input_polls", {"after_sequence": 0, "limit": 1})
        assert raw["dropped_before_cursor"] > 1024
        (out / "negative.json").write_text(
            json.dumps(
                {"replays": failures, "dense": dense, "history": raw}, indent=2
            )
        )
        print(json.dumps(results, indent=2))
        (out / "results.json").write_text(json.dumps(results, indent=2))
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
