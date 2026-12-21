"""Check IRQ recording admission on a TurboTap HuCard and a direct-pad CD boot."""

import argparse
import json
from pathlib import Path
import runpy
import subprocess
import sys

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)
from pce_launch import launch_args

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

CPU = [
    "frame_boundary",
    "pce_cpu_instruction",
    "pce_instruction_fence",
    "frame_completed",
]
IRQ = ["pce_accepted_irq", "pce_accepted_irq_fence"]
RTI = ["pce_rti_return", "pce_rti_return_fence"]
PAD = ["pce_controller_poll_with_cpu", "pce_controller_poll_fence"]
PAD_ONLY = ["pce_pad_read", "pce_pad_read_fence"]


def session(args, folder, rom, cd):
    folder.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCE_DIRECT_PAD="1" if cd else "0",
    )
    if cd:
        env["EMUCAP_MEDNAFEN_FIRMWARE"] = str(args.system_card.resolve().parent)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                launch_args(w, folder, rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, args.binary)
        status = w.call("status")
        ids = {c["id"] for c in status["recording_capability"]["event_classes"]}
        assert set(CPU) <= ids
        for c in IRQ + (RTI if args.rti else []):
            assert (c in ids) == (not cd), ids
        for c in PAD + PAD_ONLY:
            assert (c in ids) == cd, ids
        parked = w.call("get_state")
        assert ("pce_accepted_irqs" in parked) == (not cd)
        if args.rti:
            assert ("pce_rti_returns" in parked) == (not cd)
            if not cd:
                assert parked["pce_rti_returns"]["format"] == "huc6280_rti_returns_v1"
                assert parked["pce_rti_returns"]["valid"]

        def request(classes, origin, error=False):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=1,
                        event_classes=CPU + classes,
                        output_root=str(folder),
                        limits=dict(max_host_ms=30000),
                    ),
                ),
                error=error,
            )

        rejected = request(IRQ if cd else PAD, "next_frame_boundary", error=True)
        assert (IRQ[0] if cd else PAD[0]) in json.dumps(rejected), rejected
        rti_denial = None
        if cd and args.rti:
            rti_denial = request(RTI + IRQ, "next_frame_boundary", error=True)
            assert RTI[0] in json.dumps(rti_denial), rti_denial
        if cd:
            firmware = Path(launch["emucap_home"]) / "firmware/syscard3.pce"
            assert file_digest(firmware) == file_digest(args.system_card)
            w.call("step", dict(unit="frames", count=150))
        archive = request(
            PAD if cd else IRQ + (RTI if args.rti else []),
            "next_frame_boundary" if cd else "reset_release",
        )
        assert archive["integrity"] == "complete", archive
        path = Path(archive["bundle_path"])
        verify_bundle_host(path, launch)
        proof = json.loads(
            subprocess.check_output(
                [
                    args.bin / "emucap",
                    "verify-controller-polls" if cd else "verify-instruction-trace",
                    path,
                    "--manifest-sha256",
                    archive["manifest_sha256"],
                ]
            )
        )
        trace = proof["instruction_trace"] if cd else proof
        assert trace["producer_coverage"]["status"] == "native_ordinals"
        assert trace["instruction_records"] > 0
        result = dict(
            server_build=status["server_build"],
            host=launch["host_build"],
            media_sha256=file_digest(rom),
            classes=sorted(ids),
            manifest_sha256=archive["manifest_sha256"],
            instructions=trace["instruction_records"],
        )
        if cd:
            assert proof["pce_controller"] == dict(topology=1, cd_attached=True)
            assert proof["polls"] > 0 and proof["replayed"] == 0
            if args.rti:
                result["eight_class_refusal"] = rti_denial
            result.update(syscard_sha256=file_digest(firmware), polls=proof["polls"])
        else:
            counts = runpy.run_path(str(HERE / "pce-accepted-irqs.py"))["ram"](w, 0, 3)
            irq = proof["pce_irq"]
            assert list(counts) == [irq["timer"], irq["irq1"], 1]
            assert irq["first_accepted"] == irq["irq2"] == 0
            assert irq["end_accepted"] == sum(counts[:2]) and all(counts)
            result.update(irq=irq, guest_counts=list(counts))
            if args.rti:
                completed = w.call("get_state")["pce_rti_returns"]
                assert completed["valid"] and completed["completed"] == sum(counts)
                assert irq["returns"]["first_completed"] == 0
                assert irq["returns"]["end_completed"] == completed["completed"]
                legacy = request(IRQ, "next_frame_boundary")
                assert legacy["integrity"] == "complete"
                legacy_path = Path(legacy["bundle_path"])
                verify_bundle_host(legacy_path, launch)
                legacy_proof = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-instruction-trace",
                            legacy_path,
                            "--manifest-sha256",
                            legacy["manifest_sha256"],
                        ]
                    )
                )
                assert "returns" not in legacy_proof["pce_irq"]
                assert legacy_proof["pce_irq"]["first_accepted"] == irq["end_accepted"]
                result["legacy_irq"] = legacy_proof["pce_irq"]
                result["legacy_manifest_sha256"] = legacy["manifest_sha256"]
        (folder / "verified.json").write_text(json.dumps(proof, indent=2))
        return result
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "cd", "system-card", "output"):
        p.add_argument("--" + name, required=True, type=Path)
    p.add_argument("--binary", type=Path)
    p.add_argument(
        "--rti",
        action="store_true",
        help="Require the 0062 HuCard IRQ/RTI profile and check CD refusal",
    )
    args = p.parse_args()
    args.output.mkdir(parents=True)
    rom = args.output / "irq.pce"
    runpy.run_path(str(HERE / "pce-accepted-irqs.py"))["cartridge"](rom, 31, 1)
    for mode, media, cd in (("hucard-tap", rom, False), ("cd-direct", args.cd, True)):
        result = session(args, args.output / mode, media, cd)
        (args.output / (mode + ".json")).write_text(json.dumps(result, indent=2))
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
