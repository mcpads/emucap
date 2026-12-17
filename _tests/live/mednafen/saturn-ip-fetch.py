#!/usr/bin/env python3
"""Compare a Saturn initial program PC against a CUE graph in original and RAM-edited launches."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

from host_identity import host_environment, verify_launch, verify_bundle_host

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port, warmup


def check(args, name):
    out = args.output / name
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(
        None,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(args.bios.parent),
    )
    w = Witness(out, env, args.server)
    host = None
    try:
        w.process.initialize()
        host = w.launch_frozen("saturn", args.cue, media_members=args.member)
        verify_launch(host, None)
        warmup(w, w.call("status"), args.frame)
        if name == "ram-edit":
            # SH-2 BRA to self with a NOP delay slot in Work RAM High. The disc graph remains untouched.
            w.call(
                "write_memory",
                dict(
                    memory_type="workramh", address=args.pc - 0x06000000, hex="affe0009"
                ),
            )
        status = w.call("status")
        caps = status["recording_capability"]["limits"]
        r = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    frames=1,
                    origin="next_frame_boundary",
                    event_classes=[
                        "frame_boundary",
                        "saturn_master_instruction_fence",
                        "saturn_master_instruction",
                        "frame_completed",
                    ],
                    output_root=str(bundles),
                    limits=dict(
                        max_events=400000,
                        max_bytes=512 << 20,
                        max_host_ms=caps["max_host_ms"],
                    ),
                ),
            ),
        )
        bundle = Path(r["bundle_path"])
        verify_bundle_host(bundle, host)
        command = [
            args.cli,
            "lookup-saturn-ip-fetch",
            bundle,
            "--manifest-sha256",
            r["manifest_sha256"],
            "--cue",
            args.cue,
            "--address",
            hex(args.pc),
        ]
        report = json.loads(subprocess.check_output(command))
        assert report["track_file_offset"] is not None
        if name == "ram-edit":
            assert (
                report["differed"]["count"]
                and report["differed"]["first"]["opcode"] == 0xAFFE
            ), report
        else:
            assert (
                report["matched"]["count"]
                and report["matched"]["first"]["opcode"] == report["expected_halfword"]
            ), report
        first = report["differed" if name == "ram-edit" else "matched"]["first"]
        typed_cmd = command + ["--typed-ordinal", str(first["ordinal"])]
        typed = json.loads(subprocess.check_output(typed_cmd))["typed_dispatch"]
        assert typed["selected"]["pc"] == args.pc and not typed["selected"]["delay_slot"], typed
        assert typed["profile"] == "sh2" and typed["bytes_be"] == list(first["opcode"].to_bytes(2, "big"))
        assert typed["compared_file_offset"] == report["track_file_offset"]
        assert typed["media_relation"] == ("differs_from_ip" if name == "ram-edit" else "matches_ip")
        slot, target = typed["following"]
        assert slot["ordinal"] == first["ordinal"] + 1 and target["ordinal"] == first["ordinal"] + 2
        assert typed["delay_slot_execution"] == "always" and slot["delay_slot"]
        assert slot["pc"] == typed["delay_slot_pc"] == args.pc + 2
        assert not target["delay_slot"] and target["pc"] == typed["direct_target_pc"]
        # The original address and the next ordinal identify different actual instructions.
        wrong = subprocess.run(command + ["--typed-ordinal", str(slot["ordinal"])], capture_output=True)
        assert wrong.returncode != 0 and b"different virtual PC" in wrong.stderr
        slot_command = command.copy()
        slot_command[-1] = hex(slot["pc"])
        slot_only = subprocess.run(slot_command + ["--typed-ordinal", str(slot["ordinal"])],
                                   capture_output=True)
        assert slot_only.returncode and b"owning branch" in slot_only.stderr
        (out / "summary.json").write_text(
            json.dumps(
                dict(host=host["host_build"], frame=args.frame, lookup=report, typed=typed), indent=2
            )
            + "\n"
        )
    finally:
        try:
            if host is not None:
                w.call("stop", {"launch_id": host["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("cue", "bios", "output", "server", "cli"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument(
        "--member",
        action="append",
        required=True,
        help="each approved CUE member, including optional SBI",
    )
    p.add_argument("--frame", type=int, required=True)
    p.add_argument("--pc", type=lambda s: int(s, 0), required=True)
    a = p.parse_args()
    a.output.mkdir(parents=True, exist_ok=False)
    for name in ("original", "ram-edit"):
        check(a, name)
