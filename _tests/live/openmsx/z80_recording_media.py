#!/usr/bin/env python3
"""Verify a recording belongs to the MSX2 drive contents at admission."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from disk_state import fixture
from saved_coordinate import check_saved_coordinate, check_verified_restore
from z80_recording import CLASSES, ROOT, Witness, free_port


def run(output, firmware, system, bios, binaries):
    out = output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    source = out / "boot.dsk"
    fixture(source)
    original = source.read_bytes()
    digest = hashlib.sha256(original).hexdigest()
    bundles = out / "bundles"
    bundles.mkdir()
    w = Witness(out, dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(out / "home"),
                          EMUCAP_PORT=str(free_port()), EMUCAP_OPENMSX_FIRMWARE=str(firmware.resolve())), binaries/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system=system, content_path=str(source), sound=False, display=False))
        if w.call("status")["state"] != "frozen":
            w.call("pause")

        classes = CLASSES
        origin = "next_frame_boundary"
        if bios:
            advertised = {c["id"] for c in w.call("status")["recording_capability"]["event_classes"]}
            assert "msx_z80_main_bios_instruction" in advertised
            assert "msx_z80_cartridge_instruction" not in advertised
            classes = ["frame_boundary", "msx_z80_main_bios_instruction", "msx_z80_reset_fence", "frame_completed"]
            origin = "reset_release"

        def record(error=False):
            status = w.call("status")
            return w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                          arguments=dict(frames=1, origin=origin, event_classes=classes,
                                         output_root=str(bundles))), error=error)

        admitted = record()
        receipt = json.loads(subprocess.check_output([binaries / "emucap", "verify-instruction-trace",
                             admitted["bundle_path"], "--manifest-sha256", admitted["manifest_sha256"]]))
        assert receipt["instruction_records"] > 0
        manifest = json.loads((Path(admitted["bundle_path"]) / "manifest.json").read_text())
        assert manifest["runtime"]["content"]["sha256"] == digest

        file_receipt = None
        if bios:
            file_receipt = json.loads(subprocess.check_output([binaries/"emucap", "lookup-msx-main-bios-fetch",
                admitted["bundle_path"], "--manifest-sha256", admitted["manifest_sha256"],
                "--bios", bios, "--address", "0"]))
            assert file_receipt["occurrences"] >= 1 and file_receipt["file_offset"] == 0
            assert file_receipt["verified_main_bios_fetches"] > 0

        if bios:
            save = out / "disk.state"
            observation = w.call("save_state", dict(path=str(save)))["serialization_observation"]
            check_saved_coordinate(save, observation)
            check_verified_restore(w, save, observation)

        alternate = out / "alternate.dsk"
        alternate.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        for change in [dict(path=str(alternate)), dict(eject=True)]:
            w.call("change_media", dict(device="diska", **change))
            before = w.call("get_state")
            refusal = record(error=True)
            after = w.call("get_state")
            assert "live media bytes" in json.dumps(refusal), refusal
            assert before["processor_observation"] == after["processor_observation"]
        assert source.read_bytes() == original
        summary = {"sha256": digest, "instructions": receipt["instruction_records"],
                   "manifest_sha256": admitted["manifest_sha256"], "refused": ["replaced_disk", "ejected_disk"]}
        if file_receipt:
            summary["main_bios"] = file_receipt
            summary["serialization"] = observation
        (out / "summary.json").write_text(json.dumps(summary, indent=2))
        print(json.dumps(summary))
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--firmware", required=True, type=Path)
    parser.add_argument("--system", choices=["msx2", "msx2p"], default="msx2")
    parser.add_argument("--bios", type=Path, help="verify the main BIOS fetch view on a disk-only launch")
    parser.add_argument("--bin-dir", type=Path, default=ROOT/"target/release")
    args = parser.parse_args()
    run(args.output, args.firmware, args.system, args.bios, args.bin_dir.resolve())
