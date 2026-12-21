#!/usr/bin/env python3
"""Publish and strictly verify packed managed PC-98 CPU_RESETREQ windows from cold launch."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
from marked_dispatch import launch
from timer_campaign import image, ROOT

FRAME = "pc98_np2kai_reset_frame"
BLOCK = "pc98_np2kai_reset_dispatch_page"


def run(args, root):
    disk, firmware, _ = image(root, args.repo)
    folder = root / "session"
    cli = args.bin / "emucap"
    with launch(args, folder, disk, firmware) as witness:
        revision = witness.call("status")["capability_revision"]
        with subprocess.Popen(
            [cli, "verify-np2kai-reset-campaign", "--frames", str(args.frames)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        ) as verifier:
            try:
                frame = 0
                while frame < args.frames:
                    # Firmware executes ~24k IA32 instructions/field, the halted guest at most 14.
                    length = min(
                        args.dense if frame < 500 else args.sparse, args.frames - frame
                    )
                    ref = witness.call(
                        "debug",
                        dict(
                            operation="record_window",
                            known_capability_revision=revision,
                            arguments=dict(
                                origin="launch_first_instruction"
                                if frame == 0
                                else "next_frame_boundary",
                                frames=length,
                                event_classes=[
                                    "frame_boundary",
                                    FRAME,
                                    BLOCK,
                                    "frame_completed",
                                ],
                                output_root=str(folder),
                                limits=dict(max_bytes=536870912, max_host_ms=120000),
                            ),
                        ),
                    )
                    assert ref["integrity"] == "complete" and not ref["dropped"], ref
                    bundle = Path(ref["bundle_path"]).resolve(strict=True)
                    assert folder.resolve() in bundle.parents
                    print(
                        json.dumps(
                            dict(
                                bundle_path=str(bundle),
                                manifest_sha256=ref["manifest_sha256"],
                            )
                        ),
                        file=verifier.stdin,
                        flush=True,
                    )
                    ack = verifier.stdout.readline()
                    assert (
                        ack and json.loads(ack)["accepted_through"] == frame + length
                    ), (frame, ref)
                    if args.progress:
                        args.progress.write_text(str(frame + length) + "\n")
                    shutil.rmtree(bundle)
                    frame += length
                verifier.stdin.close()
                receipt = json.loads(verifier.stdout.readline())
                assert verifier.wait() == 0
            finally:
                if verifier.poll() is None:
                    verifier.kill()
        ram = witness.call(
            "read_memory", dict(memory_type="cpu", address=0x5000, length=6)
        )["hex"]
        if args.frames == 3600:
            assert ram == "920a920aa598" and receipt["closing"] == [
                3600,
                4,
                12134322,
                194242,
            ]
            assert (
                len(receipt["hardware_resets"]) == 1 and receipt["empty_frames"] == 399
            )
        return dict(ram=ram, receipt=receipt)


def compare(first, second):
    """Compare only independently verified receipts from two different cold launches."""
    a, b = first["receipt"], second["receipt"]
    assert a["windows"] != b["windows"], "choose distinct partitions"
    assert a["runtime"]["launch_id"] != b["runtime"]["launch_id"]
    for key in (
        "frames",
        "f_start",
        "closing",
        "empty_frames",
        "hardware_resets",
        "stream_sha256",
    ):
        assert a[key] == b[key], key
    for key in a["runtime"].keys() | b["runtime"].keys():
        if key != "launch_id":
            assert a["runtime"][key] == b["runtime"][key], key
    assert first["ram"] == second["ram"]
    return dict(windows=[a["windows"], b["windows"]], stream_sha256=a["stream_sha256"])


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ["repo", "bin", "core", "build-info", "output", "progress"]:
        p.add_argument("--" + name, type=Path, required=name == "output")
    p.add_argument(
        "--compare-with",
        type=Path,
        help="compare prior verified receipt with this fresh launch",
    )
    p.add_argument("--dense", type=int, default=4)
    p.add_argument("--sparse", type=int, default=16)
    p.add_argument("--frames", type=int, default=3600)
    a = p.parse_args()
    a.repo = (a.repo or ROOT).resolve()
    a.bin = (a.bin or a.repo / "target/release").resolve()
    if bool(a.core) != bool(a.build_info) or min(a.dense, a.sparse, a.frames) < 1:
        p.error("supply both core overrides together and positive counts")
    with tempfile.TemporaryDirectory(prefix="np2-reset-managed-") as d:
        result = run(a, Path(d))
        if a.compare_with:
            result["comparison"] = compare(
                json.loads(a.compare_with.read_text()), result
            )
        a.output.write_text(json.dumps(result, indent=2) + "\n")
