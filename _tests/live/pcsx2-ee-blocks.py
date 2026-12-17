#!/usr/bin/env python3
"""Verify native EIB1 EE frames. Generated ELF also compares every decoded cell to scalar output from a save."""

import argparse
import hashlib
from importlib import import_module
import json
import os
from pathlib import Path
import struct
import subprocess
import time
from instruction_block import decoded_rows
from observation_speed import ROOT, Witness, free_port

scalar = import_module("pcsx2-ee-recording")
BLOCK = "ps2_ee_instruction_block"
FIELDS = (
    ["pc", "opcode", "delay_slot"]
    + [f"r{i}_{half}" for i in range(32) for half in ("lo", "hi")]
    + ["hi_lo", "hi_hi", "lo_lo", "lo_hi", "sa"]
    + [f"cp0_{i}" for i in range(32)]
    + [f"fpr{i}" for i in range(32)]
    + [
        "fcr0",
        "fcr31",
        "acc",
        "acc_flag",
        "pccr",
        "pcr0",
        "pcr1",
        "cp0_last_cycle",
        "perf0_last_cycle",
        "perf1_last_cycle",
    ]
)


def events(ref, class_id):
    for path in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
        with path.open() as stream:
            for line in stream:
                row = json.loads(line)
                if row["class"] == class_id:
                    yield row


def full_rows(ref):
    for event in events(ref, BLOCK):
        yield from decoded_rows(event, 292)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bios", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--content", type=Path)
    parser.add_argument("--start-frame", type=int, default=240)
    parser.add_argument("--minimum-rows", type=int, default=1)
    parser.add_argument("--runtime-root", type=Path, help="short private directory for the PINE socket")
    a = parser.parse_args()
    d = a.output.resolve()
    d.mkdir(parents=True, exist_ok=False)
    runtime = d / "home"
    if a.runtime_root:
        runtime = a.runtime_root.resolve()
        runtime.mkdir(mode=0o700, parents=True, exist_ok=False)
    game = a.content.resolve() if a.content else d / "dispatch.elf"
    if not a.content:
        scalar.fixture(game)
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(runtime),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCSX2_BIOS=str(a.bios.resolve()),
        EMUCAP_PCSX2_EE_ENGINE="interpreter",
    )
    if a.binary:
        env["EMUCAP_PCSX2_BIN"] = str(a.binary.resolve())
    w = Witness(d, env)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call("launch_plan", {"system": "ps2", "content_path": str(game)})
        assert plan["ready_to_launch"], plan
        launch = w.call("launch", {**plan["preferred_launcher"]["args"], "display": False, "sound": False})
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        w.speed({"mode": "unlimited"})
        status = w.call("status")
        assert {scalar.OP, BLOCK, scalar.FENCE}.issubset(
            x["id"] for x in status["recording_capability"]["event_classes"]
        )
        frame = status["recording"]["frame"]
        assert frame < a.start_frame
        while frame < a.start_frame:
            w.call("step", {"unit": "frames", "count": min(60, a.start_frame - frame)})
            frame = w.call("status")["recording"]["frame"]

        def capture(kind, **limits):
            return w.call(
                "debug",
                {
                    "operation": "record_window",
                    "known_capability_revision": status["capability_revision"],
                    "arguments": {
                        "origin": "next_frame_boundary",
                        "frames": 1,
                        "event_classes": ["frame_boundary", kind, scalar.FENCE, "frame_completed"],
                        "output_root": str(d),
                        "limits": {"max_host_ms": 120000, **limits},
                    },
                },
            )

        if not a.content:
            w.call("save_state", {"path": str(d / "origin.p2s")})
        capturing = time.monotonic()
        ref = capture(BLOCK)
        assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
        capture_seconds = time.monotonic() - capturing
        verifying = time.monotonic()
        verdict = json.loads(
            subprocess.check_output(
                [
                    ROOT / "target/release/emucap",
                    "verify-instruction-trace",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ]
            )
        )
        coverage = verdict["producer_coverage"]
        count = coverage["end_ordinal_exclusive"] - coverage["first_ordinal"]
        assert (
            coverage["status"] == "native_ordinals"
            and count == verdict["instruction_records"]
            and count >= a.minimum_rows
        )
        result = {
            "ref": ref,
            "coverage": coverage,
            "logical_rows": count,
            "capture_seconds": capture_seconds,
            "verify_seconds": time.monotonic() - verifying,
            "physical_blocks": ref["events"] - 4,
            "start_frame": a.start_frame,
            "receipt": verdict,
        }
        if not a.content:
            w.call("load_state", {"path": str(d / "origin.p2s")})
            old = capture(scalar.OP)
            prior = scalar.inspect(ROOT / "target/release/emucap", old, True)
            assert prior["count"] == count
            digest = hashlib.sha256()
            matched = 0
            for (ordinal, tick, state), row in zip(full_rows(ref), events(old, scalar.OP), strict=True):
                p = row["payload"]
                expected = struct.pack("<146Q", *(int(p[name]) for name in FIELDS))
                assert bytes(state) == expected and tick == row["clock"]["tick"], (matched, p["pc"])
                assert ordinal == coverage["first_ordinal"] + matched
                digest.update(struct.pack("<Q", tick) + state)
                matched += 1
            assert matched == count
            result["scalar_equivalence"] = {
                "full_rows": matched,
                "tick_and_292_cells_sha256": digest.hexdigest(),
            }
            w.call("load_state", {"path": str(d / "origin.p2s")})
            bounded = capture(BLOCK, max_events=4)
            assert bounded["integrity"] != "complete" and bounded["dropped"] > 0, bounded
            assert bounded["events"] + bounded["dropped"] == ref["events"], bounded
            assert bounded["final_execution_state"] == "frozen"
            result["bounded"] = bounded
        (d / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    finally:
        try:
            if launch:
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
