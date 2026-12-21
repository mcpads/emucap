#!/usr/bin/env python3
"""Check Xbox EIB1 recording through the managed single-instruction TCG backend."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--firmware", type=Path, required=True)
    p.add_argument("--content", type=Path, required=True)
    p.add_argument("--frame", type=int, default=1)
    p.add_argument("--reset-fixture", action="store_true")
    p.add_argument("--device-events", action="store_true", help="retain native producer observations for each verified window")
    p.add_argument(
        "--fifo-state",
        action="store_true",
        help="read Xbox kernel PFIFO cache registers while frozen around save/load",
    )
    a = p.parse_args()
    d = a.output.resolve()
    d.mkdir(parents=True, exist_ok=False)
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_XEMU_FIRMWARE=str(a.firmware.resolve()),
    )
    w = Witness(d, env)
    launched = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launched = w.launch_frozen("xbox", a.content)
        ordinary = w.call("status")
        assert ordinary["state"] == "frozen" and launched["execution_profile"] is None
        assert "recording_capability" not in ordinary and "record_window" not in ordinary["methods"]
        assert "get_trace" not in ordinary["methods"]
        w.call("stop", {"launch_id": launched["launch_id"]})
        launched = None
        launched = w.launch_frozen("xbox", a.content, execution_profile="instruction_recording")
        st = w.call("status")
        assert st["state"] == "frozen", st
        profile = launched["execution_profile"]
        assert profile["id"] == "xbox_tcg_instruction_recording"
        assert st["recording"]["execution_profile"] == profile
        assert {"record_window", "get_trace"} <= set(st["methods"])
        current = d / "home" / "sessions" / str(launched["port"]) / "current.json"
        assert json.loads(current.read_text())["execution_profile"] == profile
        w.speed({"mode": "unlimited"})
        if a.reset_fixture:
            w.call("step", {"unit": "instructions", "count": 7})

        def step(n):
            value = w.call("step", {"unit": "frames", "count": n})
            assert value["status"] == "completed", value

        remaining = a.frame
        while remaining:
            batch = min(remaining, 30)
            step(batch)
            remaining -= batch
        save = {"path": str(d / "start.state")}
        samples = []

        def sample_fifo(phase):
            if not a.fifo_state:
                return
            # The CPU virtual BAR mapping is specific to this Xbox kernel. Reads are
            # ordinary MMIO reads. They are ordered, not an atomic GPU snapshot.
            raw = w.call(
                "read_memory",
                {"memory_type": "cpu", "address": 0xFD003200, "length": 0xB0},
            )
            span = bytes.fromhex(raw["hex"])
            assert len(span) == 0xB0
            registers = dict(
                push0=0,
                push1=4,
                dma_push=0x20,
                dma_state=0x28,
                dma_instance=0x2C,
                dma_put=0x40,
                dma_get=0x44,
                dma_subroutine=0x4C,
                pull0=0x50,
                pull1=0x54,
                dma_dcount=0xA0,
                dma_get_jmp_shadow=0xA4,
                dma_rsvd_shadow=0xA8,
                dma_data_shadow=0xAC,
            )
            values = {
                key: int.from_bytes(span[off : off + 4], "little")
                for key, off in registers.items()
            }
            samples.append(dict(phase=phase, registers=values, cache1_hex=raw["hex"]))
            (d / "fifo-state.json").write_text(json.dumps(samples, indent=2) + "\n")

        sample_fifo("before_save")
        w.call("save_state", save)
        sample_fifo("after_save")

        def device_snapshot():
            revision = w.call("status")["capability_revision"]
            return w.call("debug", {"operation": "get_trace", "arguments": {"count": 1},
                          "known_capability_revision": revision})["device_events"]

        def record(label):
            st = w.call("status")
            before = device_snapshot() if a.device_events else None
            start = time.monotonic()
            ref = w.call(
                "debug",
                {
                    "operation": "record_window",
                    "known_capability_revision": st["capability_revision"],
                    "arguments": {
                        "origin": "next_frame_boundary",
                        "frames": 1,
                        "event_classes": [
                            "frame_boundary",
                            "xbox_x86_instruction_block",
                            "xbox_x86_instruction_fence",
                            "frame_completed",
                        ],
                        "output_root": str(d),
                        "limits": {
                            "max_host_ms": 120000,
                            "max_events": 100000,
                            "max_bytes": 1024 * 1024 * 1024,
                        },
                    },
                },
            )
            assert ref["integrity"] == "complete", ref
            if before is not None:
                after = device_snapshot()
                assert before["epoch"] == after["epoch"]
                assert after["first_sequence"] <= before["next_sequence"] <= after["next_sequence"]
                events = [e for e in after["events"] if e["sequence"] >= before["next_sequence"]]
                assert len(events) == after["next_sequence"] - before["next_sequence"]
                (d / f"{label}-devices.json").write_text(json.dumps({
                    "epoch":after["epoch"], "before":before["next_sequence"],"after":after["next_sequence"],
                    "manifest_sha256":ref["manifest_sha256"], "events":events},indent=2)+"\n")
            v = json.loads(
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
            assert v["producer_coverage"]["status"] == "native_ordinals"
            assert (
                v["instruction_records"]
                == v["producer_coverage"]["end_ordinal_exclusive"]
                - v["producer_coverage"]["first_ordinal"]
            )
            return {
                "bundle": ref,
                "frame": v["f_start"],
                "rows": v["instruction_records"],
                "coverage": v["producer_coverage"],
                "chunk_chain": v["chunks"][-1]["chain_sha256"] if v["chunks"] else None,
                "seconds": time.monotonic() - start,
            }

        first = record("first")
        w.call("load_state", save)
        sample_fifo("after_load")
        repeat = record("restored")
        (d / "result.json").write_text(
            json.dumps({"first": first, "restored": repeat}, indent=2)
        )
        for key in ("frame", "rows", "chunk_chain"):
            assert first[key] == repeat[key], (key, first[key], repeat[key])
        assert first["coverage"]["first_ordinal"] == repeat["coverage"]["first_ordinal"]
        assert first["coverage"]["clock_epoch"] != repeat["coverage"]["clock_epoch"]
    finally:
        if launched:
            w.call("stop", {"launch_id": launched["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    main()
