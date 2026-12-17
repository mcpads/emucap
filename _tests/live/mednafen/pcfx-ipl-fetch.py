#!/usr/bin/env python3
"""Compare a PC-FX boot entry against a CUE graph in original and RAM-edited launches."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

from host_identity import host_environment, verify_launch, verify_bundle_host

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port, warmup


def record_ipl_field(w, bundles, typed):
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
                    "pcfx_v810_program_fence" if typed else "pcfx_instruction_fence",
                    "pcfx_v810_program_instruction" if typed else "pcfx_cpu_instruction",
                    "frame_completed",
                ],
                output_root=str(bundles),
                limits={
                    k: caps[k] for k in ("max_events", "max_bytes", "max_host_ms")
                },
            ),
        ),
    )
    bundle = Path(r["bundle_path"])
    return bundle, r["manifest_sha256"]


def check(args, name):
    out = args.output / name
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(
        args.mednafen,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PCFX_BIOS=str(args.bios),
        EMUCAP_MEDNAFEN_FIRMWARE=str(args.bios.parent),
    )
    w = Witness(out, env, args.server)
    host = None
    try:
        w.process.initialize()
        host = w.launch_frozen("pcfx", args.cue, media_members=args.member)
        verify_launch(host, args.mednafen)
        warmup(w, w.call("status"), args.frame)
        if name == "ram-edit":
            # V810 BR to self in mutable guest RAM. The disc graph remains untouched.
            w.call("write_memory", dict(memory_type="ram", address=args.pc, hex="008a"))
        if name == "extension-edit":
            w.call("write_memory", dict(memory_type="ram", address=args.pc + 2, hex="3412"))
        bundle, manifest = record_ipl_field(w, bundles, args.typed)
        verify_bundle_host(bundle, host)
        command = [
            args.cli,
            "lookup-pcfx-ipl-fetch",
            bundle,
            "--manifest-sha256",
            manifest,
            "--cue",
            args.cue,
            "--address",
            hex(args.pc),
        ]
        report = json.loads(subprocess.check_output(command))
        assert report["entry"] == args.pc and report["track_file_offset"] is not None
        if name == "ram-edit":
            assert (
                report["differed"]["count"]
                and report["differed"]["first"]["opcode"] == 0x8A00
            ), report
        else:
            assert (
                report["matched"]["count"]
                and report["matched"]["first"]["opcode"] == report["expected_halfword"]
            ), report
        if args.typed:
            sample = report["differed" if name == "ram-edit" else "matched"]["first"]
            typed_command = [*command, "--typed-ordinal", str(sample["ordinal"])]
            selected = json.loads(subprocess.check_output(typed_command))["typed"]
            assert selected["pc"] == args.pc and selected["ordinal"] == sample["ordinal"]
            assert selected["matches_ipl"] == (name == "original") and selected["next_pc"] is not None, selected
            if name == "ram-edit":
                assert selected["executed_bytes"] == "008a" and selected["branch_taken"]
                assert selected["next_pc"] == selected["expected_branch_pc"] == args.pc, selected
            else:
                assert selected["executed_bytes"].startswith("40a1")
                assert selected["next_pc"] == selected["fallthrough"] == args.pc + 4
                after = 0x1234 if name == "extension-edit" else 0x1000
                assert selected["gprs_after"][10] == after
                assert any(d["register"] == 10 for d in selected["changed_registers"]) == (selected["gprs_before"][10] != after)
                if name == "extension-edit":
                    assert selected["executed_bytes"] == "40a13412"
            report["typed"] = selected
        (out / "summary.json").write_text(
            json.dumps(
                dict(host=host["host_build"], frame=args.frame, lookup=report), indent=2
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
    p.add_argument("--typed", action="store_true")
    p.add_argument("--mednafen", type=Path)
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
    for name in (("original", "extension-edit", "ram-edit") if a.typed else ("original", "ram-edit")):
        check(a, name)
