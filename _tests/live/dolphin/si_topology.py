#!/usr/bin/env python3
"""Check live GameCube SI eligibility across input ownership and state-restored devices."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import tempfile

from record_window import BLOCK, FENCE, Witness, cli_json, free_port

PUBLICATION = "dolphin_gc_si_publication"
PAD_FENCE = "dolphin_gc_si_fence"
BASE = ["frame_boundary", BLOCK, FENCE, "frame_completed"]
JOINT = BASE + [PUBLICATION, PAD_FENCE]


@contextmanager
def launched(args, work, system, guest, record=True, config=None):
    work.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("EMUCAP_")}
    env.update(EMUCAP_REPO_ROOT=str(args.repo), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(work / "home"))
    if args.native:
        env["EMUCAP_DOLPHIN_HEADLESS_BIN"] = str(args.native)
    if config:
        env["EMUCAP_DOLPHIN_CONFIG_DIR"] = str(config)
    witness = Witness(work, env, args.bin / "emucap-mcp")
    session = None
    try:
        witness.process.initialize()
        opts = dict(system=system, content_path=str(guest), display=False, sound=False)
        if record:
            opts["execution_profile"] = "instruction_recording"
        session = witness.call("launch", opts)
        witness.call("pause")
        yield witness
    finally:
        try:
            if session:
                witness.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            witness.process.close()


def observe(w, expected):
    state = w.call("status")
    # Native eligibility and the negotiated public recording view must agree.
    cap = state["recording_capability"]
    classes = {item["id"] for item in cap["event_classes"]}
    assert set(BASE) <= classes and (PUBLICATION in classes) == expected, classes
    assert (PAD_FENCE in classes) == expected
    assert (cap.get("poll_replay") == "gc_si_pad0_replay_v1") == expected
    return dict(eligible=expected, revision=cap["revision"],
                public_revision=state["capability_revision"], frame=state["frame"])


def set_pad(w, buttons):
    revision = w.call("debug", {"operation": "describe"})["capability_revision"]
    return w.call("debug", dict(operation="set_input", known_capability_revision=revision,
                                arguments=dict(port=0, buttons=buttons)))


def record(args, w, work, classes, fail=False, stale_revision=None):
    work.mkdir()
    rev = stale_revision or w.call("debug", dict(operation="describe"))["capability_revision"]
    ref = w.call("debug", dict(operation="record_window", known_capability_revision=rev,
                               arguments=dict(frames=1, origin="next_frame_boundary",
                                              output_root=str(work), event_classes=classes,
                                              limits={"max_host_ms": 120000})), error=fail)
    if fail:
        assert not list(work.glob("*/manifest.json"))
        error = ref.get("error") or {}
        if stale_revision:
            assert error.get("code") == "bad_state", ref
            assert "debug capability revision changed" in error.get("message", ""), ref
        else:
            assert "dolphin_gc_si_publication is not advertised" in error.get("message", ""), ref
        return error["message"]
    result = cli_json(args.bin / "emucap", "verify-instruction-trace", ref["bundle_path"],
                      "--manifest-sha256", ref["manifest_sha256"])
    return dict(manifest_sha256=ref["manifest_sha256"],
                strict_dispatches=result["instruction_records"])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "gamecube", "wii", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--native", type=Path)
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="emucap-si-topology-") as tmp:
        root = Path(tmp)
        config = root / "profile"
        config.mkdir()
        (config/"Dolphin.ini").write_text("[Core]\nCPUCore = 0\nCPUThread = False\nSIDevice0 = 6\nSIDevice1 = 6\n")
        raw = root / "two-pads.sav"
        with launched(args, root/"two-pad-source", "gamecube", args.gamecube, False, config) as w:
            w.call("step", dict(unit="frames", count=3))
            w.call("save_state", dict(path=str(raw)))
        report = {"two_pad_state_sha256": hashlib.sha256(raw.read_bytes()).hexdigest()}
        with launched(args, root/"gamecube", "gamecube", args.gamecube) as w:
            report["standard"] = observe(w, True)
            set_pad(w, ["A"])
            report["held"] = observe(w, False)
            prior = report["standard"]["public_revision"]
            assert prior != report["held"]["public_revision"]
            report["stale_base_rejection"] = record(args, w, root/"reject-stale-base", BASE, True, prior)
            assert observe(w, False)["frame"] == report["held"]["frame"]
            report["held_rejection"] = record(args, w, root/"reject-held", JOINT, True)
            assert observe(w, False)["frame"] == report["held"]["frame"]
            report["held_cpu_archive"] = record(args, w, root/"held-cpu", BASE)
            set_pad(w, [])
            report["released"] = observe(w, True)
            w.call("load_state", dict(path=str(raw)))
            report["restored_two_pads"] = observe(w, False)
            report["two_pad_rejection"] = record(args, w, root/"reject-two", JOINT, True)
            assert observe(w, False)["frame"] == report["restored_two_pads"]["frame"]
            report["two_pad_cpu_archive"] = record(args, w, root/"two-cpu", BASE)
        with launched(args, root/"wii", "wii", args.wii) as w:
            report["wii"] = observe(w, False)
            report["wii_rejection"] = record(args, w, root/"reject-wii", JOINT, True)
            report["wii_cpu_archive"] = record(args, w, root/"wii-cpu", BASE)
        (args.output/"result.json").write_text(json.dumps(report, indent=2)+"\n")

if __name__ == "__main__":
    main()
