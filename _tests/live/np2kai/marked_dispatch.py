#!/usr/bin/env python3
"""Compare a native PC-98 HDI field with generation-independent, calibrated saved-origin dispatches."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from processor_clock import ROOT, Witness, fixture, free_port

sys.path.insert(0, str(ROOT / "_tests/live/dolphin"))
from saved_dispatch import calibrate, debug, index, packet, write_packet

OP = "pc98_np2kai_ia32_instruction"
FRAME = OP + "_fence"
SAVED = "pc98_np2kai_ia32_save_fence"


@contextmanager
def launch(args, folder, disk, firmware, *, fixed=True):
    folder.mkdir()
    env = dict(
        {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("EMUCAP_NP2KAI_")
        },
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_NP2KAI_FIRMWARE=str(firmware),
    )
    if args.core:
        env.update(
            EMUCAP_NP2KAI_CORE=str(args.core),
            EMUCAP_NP2KAI_BUILD_INFO=str(args.build_info),
        )
    w = Witness(folder, env, binary=args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system="pc98",
                pc98_backend="np2kai",
                content_path=str(disk),
                sound=False,
                display=False,
                start_frozen=True,
                **({"execution_profile": "repeatable"} if fixed else {})
            ),
        )
        cap = w.call("status")["recording_capability"]
        assert (SAVED in {c["id"] for c in cap["event_classes"]}) == fixed
        assert ("external_save_alignment" in cap["origins"]) == fixed
        yield w
    finally:
        try:
            if session:
                w.call("stop", {"launch_id": session["launch_id"]})
        finally:
            w.process.close()


def record(w, cli, directory, save=None, frames=1, expect_mismatch=False, refs=None):
    cls = SAVED if save else FRAME
    r = debug(
        w,
        "record_window",
        dict(
            origin="external_save_alignment" if save else "next_frame_boundary",
            frames=frames,
            event_classes=["frame_boundary", OP, cls, "frame_completed"],
            output_root=str(directory),
            **({"save_start": save} if save else {})
        ),
    )
    if expect_mismatch:
        assert r["integrity"] != "complete" and r["cleanup"]["hooks"] == "released", r
        terminal = json.loads((Path(r["bundle_path"]) / "manifest.json").read_text())[
            "terminal"
        ]
        assert "calibration" in terminal["reason"], terminal
        return r["manifest_sha256"]
    assert r["integrity"] == "complete", r
    bundle = Path(r["bundle_path"])
    if refs is not None:
        refs.append(r)
    receipt = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                bundle,
                "--manifest-sha256",
                r["manifest_sha256"],
            ]
        )
    )
    digest = hashlib.sha256()
    count = 0
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as f:
            for line in f:
                e = json.loads(line)
                if e["class"] != OP:
                    continue
                p = e["payload"]
                if save and count == 0:
                    assert p["ordinal"] == 0 and p["epoch"] > 0
                p.pop("epoch")
                p.pop("ordinal")
                digest.update(
                    json.dumps(
                        [e["frame"], e["clock"]["tick"], p],
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode()
                    + b"\n"
                )
                count += 1
    assert count == receipt["instruction_records"] > 0
    return {
        "manifest": r["manifest_sha256"],
        "count": count,
        "sha256": digest.hexdigest(),
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for name in ("repo", "bin", "output", "core", "build-info", "content", "firmware"):
        ap.add_argument(
            "--" + name, type=Path, required=name in ("repo", "bin", "output")
        )
    ap.add_argument("--field", type=int, default=520)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    cli = args.bin / "emucap"
    with tempfile.TemporaryDirectory(prefix="np2kai-marked-managed-") as d:
        work = Path(d).resolve()
        disk, fw = fixture(work)
        if args.content:
            shutil.copyfile(args.content, disk)
            if args.firmware:
                fw = args.firmware
        else:
            guest = work / "dispatch.bin"
            subprocess.run(
                [
                    "nasm",
                    "-f",
                    "bin",
                    args.repo / "adapters/np2kai/tests/dispatch-fixture.asm",
                    "-o",
                    guest,
                ],
                check=True,
            )
            with disk.open("r+b") as stream:
                stream.seek(4096)
                stream.write(guest.read_bytes())
        relocated = work / "relocated.hdi"
        shutil.copyfile(disk, relocated)
        pending, final = work / "pending", work / "final"
        with launch(args, work / "ordinary", disk, fw, fixed=False) as w:
            refusal = w.call(
                "save_state",
                {"path": str(pending), "mark_external_origin": True},
                error=True,
            )
            assert refusal["error"] and not pending.exists()
        with launch(args, work / "source", disk, fw) as w:
            w.speed({"mode": "unlimited"})
            w.call("step", {"unit": "frames", "count": args.field})
            w.call("save_state", {"path": str(pending), "mark_external_origin": True})
            calibrate(w, pending, final, fail=True)
            assert not final.exists()
            baseline = record(w, cli, work, frames=2)
        with launch(args, work / "calibration", relocated, fw) as w:
            calibrated = calibrate(w, pending, final)
            assert calibrated["status"] == "calibrated"
            saved = json.loads(
                subprocess.check_output([cli, "inspect-np2kai-save", final])
            )
            assert (
                saved["alignment_frames"] == 0
                and len(saved["alignment"]["first_row_le"]) == 384
            )
            w.speed({"mode": "unlimited"})
            w.call("step", {"unit": "frames", "count": 120})
            before_restore = w.call("status")["frame"]
            assert before_restore >= saved["alignment"]["saved_frame"] + 120
            whole = []
            after_calibration = record(w, cli, work, saved, frames=2, refs=whole)
        with launch(args, work / "replay", relocated, fw) as w:
            split = []
            head = record(w, cli, work, saved, refs=split)
            tail = record(w, cli, work, refs=split)

            def make_index(name, refs):
                scopes = [
                    json.loads((Path(r["bundle_path"]) / "manifest.json").read_text())
                    for r in refs
                ]
                return index(work / name, refs, scopes)

            comparison = json.loads(
                subprocess.check_output(
                    [
                        cli,
                        "compare-instruction-campaigns",
                        make_index("replay", split),
                        make_index("calibration", whole),
                    ]
                )
            )
            assert (
                comparison["first"]["instruction_records"]
                == head["count"] + tail["count"]
                == baseline["count"]
            )
            restored = {
                "count": head["count"] + tail["count"],
                "campaign": comparison["dispatch_sha256"],
                "split": [head, tail],
            }
            marker, raw = packet(final, b"NPIA3S01")
            altered = bytearray.fromhex(marker["first_row_le"])
            altered[32] ^= 1
            forged = work / "wrong-first"
            write_packet(
                forged, dict(marker, first_row_le=altered.hex()), raw, b"NPIA3S01"
            )
            wrong = json.loads(
                subprocess.check_output([cli, "inspect-np2kai-save", forged])
            )
            refused = record(w, cli, work, wrong, expect_mismatch=True)
            mounted = Path(w.call("status")["mounted_media"][0]["path"]).resolve()
            assert mounted.is_relative_to(work), mounted
            with mounted.open("r+b") as guest_disk:
                guest_disk.seek(-1, os.SEEK_END)
                byte = guest_disk.read(1)[0]
                guest_disk.seek(-1, os.SEEK_END)
                guest_disk.write(bytes([byte ^ 1]))
            mismatch = calibrate(w, pending, work / "wrong-disk-marker", fail=True)
            assert "current bytes differ" in json.dumps(mismatch), mismatch
            assert not (work / "wrong-disk-marker").exists()
        assert baseline["sha256"] == after_calibration["sha256"]
        assert baseline["count"] == restored["count"] == after_calibration["count"]
        proof = dict(
            frame_before_restore=before_restore,
            source=baseline,
            after_calibration=after_calibration,
            restored=restored,
            source_disk=hashlib.sha256(disk.read_bytes()).hexdigest(),
            wrong_first_manifest=refused,
            saved_frame=saved["alignment"]["saved_frame"],
            save_sha256=saved["sha256"],
            same_generation_rejected=True,
            modified_mounted_disk_rejected=True,
        )
        (args.output / "result.json").write_text(json.dumps(proof, indent=2) + "\n")


if __name__ == "__main__":
    main()
