#!/usr/bin/env python3
"""Check Remote1 recording ownership and calibrate a real IOS ACL queue in a marked Wii save."""

import argparse
from pathlib import Path
import tempfile

from record_window import cli_json, dump, verify_trace
from saved_dispatch import calibrate, capture, debug, packet, write_packet
from si_topology import BASE, launched, set_pad

PUBLICATION = "dolphin_wii_acl_publication"
FENCE = "dolphin_wii_acl_fence"


def view(w, eligible):
    state = w.call("status")
    cap = state["recording_capability"]
    classes = {c["id"] for c in cap["event_classes"]}
    assert set(BASE) <= classes
    assert (PUBLICATION in classes) == (FENCE in classes) == eligible
    assert (cap.get("poll_replay") == "wii_acl_remote1_replay_v1") == eligible
    return {"frame": state["frame"], "revision": state["capability_revision"]}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "bin", "wii", "output"):
        p.add_argument("--" + key, type=Path, required=True)
    p.add_argument("--native", type=Path)
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="emucap-wii-acl-topology-") as tmp:
        work = Path(tmp)
        pending, final = work / "pending.state", work / "calibrated.state"
        with launched(args, work / "origin", "wii", args.wii) as w:
            initial = view(w, True)
            set_pad(w, ["A"])
            held = view(w, False)
            assert initial["frame"] == held["frame"] and initial["revision"] != held["revision"]
            options = dict(origin="next_frame_boundary", frames=1, output_root=str(work),
                           event_classes=BASE)
            stale = w.call("debug", dict(operation="record_window", arguments=options,
                           known_capability_revision=initial["revision"]), error=True)
            assert stale["error"]["code"] == "bad_state" and "revision" in stale["error"]["message"]
            options["event_classes"] = BASE + [PUBLICATION, FENCE]
            refused = debug(w, "record_window", options, fail=True)
            assert PUBLICATION in refused["error"]["message"] and view(w, False) == held
            assert not list(work.glob("*/manifest.json"))
            set_pad(w, [])
            assert view(w, True) == initial
            basis = capture(w, work, 1)
            assert basis["integrity"] == "complete"
            w.call("save_state", dict(path=str(pending), mark_external_origin=True))
            pending_marker, raw = packet(pending, b"DLPPCP02")
            queue = pending_marker["wii_acl_queue"]
            assert queue["version"] == 2
            bad_queue = dict(queue, reports_le=queue["reports_le"] + "00")
            forged = work / "wrong-reports.state"
            write_packet(forged, dict(pending_marker, wii_acl_queue=bad_queue), raw, b"DLPPCP02")
        with launched(args, work / "calibration", "wii", args.wii) as w:
            rejected = calibrate(w, forged, final, fail=True)
            assert rejected["error"] and not final.exists()
            calibrated = calibrate(w, pending, final)
            assert calibrated["status"] == "calibrated"
            final_marker, _ = packet(final, b"DLPPCS02")
            declared = cli_json(args.bin / "emucap", "inspect-dolphin-save", str(final))
            frame_before_restore = w.call("status")["frame"]
            assert frame_before_restore == calibrated["final_frame"] == final_marker["saved_frame"] + 1
            restored = capture(w, work, 1, declared)
            assert restored["integrity"] == "complete", restored
            cpu = verify_trace(args.bin / "emucap", restored)
            assert cpu["instruction_records"] > 0
        assert queue == final_marker["wii_acl_queue"]
        assert queue == declared["alignment"]["wii_acl_queue"]
        dump(args.output / "result.json", dict(
            initial=initial, held=held, stale_rejection=stale["error"]["code"],
            held_rejection=refused["error"]["message"], basis=basis["manifest_sha256"],
            marked_state_sha256=declared["sha256"], queue=queue,
            frame_before_restore=frame_before_restore,
            restored_cpu_dispatches=cpu["instruction_records"],
            altered_reports_rejection=rejected["error"]["message"],
            saved_frame=final_marker["saved_frame"], first_tick=final_marker["first_tick"],
        ))


if __name__ == "__main__":
    main()
