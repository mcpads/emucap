#!/usr/bin/env python3
"""Exercise PPSSPP preflight rejection and late apply failure through managed Control.

Use the depth PRX from psp-dispatch-fixture.py --renderer and the dependencies
of psp-render-restore.py. Defaults to the GUI. A headless run still requires renderer images.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import sys
import uuid

from PIL import Image

LIVE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LIVE))
from input_pacing import Session  # noqa: E402
from observation_speed import ROOT, Witness, free_port, warmup  # noqa: E402


def at_halt(w, path):
    before = w.call("status")
    assert before["state"] == "frozen"
    w.call("screenshot", {"save_path": str(path)})
    with Image.open(path) as image:
        assert image.size == (480, 272)
        rgb = image.convert("RGB").tobytes()
    after = w.call("status")
    assert after["state"] == "frozen" and after["frame"] == before["frame"]
    return before["frame"], hashlib.sha256(rgb).hexdigest()


def stop_checked(session, out, name):
    assert session.launch
    expected = session.launch["launch_id"]
    receipt = session.stop()
    (out / name).write_text(json.dumps(receipt, indent=2))
    assert receipt["launch_id"] == expected and receipt["stopped"], receipt
    assert receipt["runtime_instance"]["process_state"] == "exited", receipt
    return receipt


def check(w, session, out, native, *, display=True):
    status = session.start()
    launch_id = session.launch["launch_id"]
    assert session.launch["display"] is display
    if not display:
        assert not status.get("recording_capability")
    w.speed({"mode": "unlimited"})
    warmup(w, status, 10)
    origin = out / "origin.ppst"
    w.call("save_state", {"path": str(origin)})
    info, original = native["parse_state"](origin)
    assert info["image_count"] > 0
    if not display:
        assert info["backend"] == 0, info["backend"]
    initial = at_halt(w, out / "origin.png")
    step = {"unit": "frames", "count": 1}
    assert w.call("step", step)["status"] == "completed"
    advanced = at_halt(w, out / "advanced.png")
    assert initial[1] != advanced[1]

    def reject(case, reason):
        broken = out / (case + ".ppst")
        broken.write_bytes(native["damaged"](case, original))
        error = w.call("load_state", {"path": str(broken)}, error=True)
        assert reason in json.dumps(error), error

    reject("reference", "emucap state preflight rejected")
    assert advanced == at_halt(w, out / "rejected.png")
    w.call("load_state", {"path": str(origin)})
    assert initial == at_halt(w, out / "restored.png")
    assert w.call("step", step)["status"] == "completed"
    assert advanced == at_halt(w, out / "replayed.png")

    reject("partial", "emucap renderer apply unverified")
    blocked = w.call("step", step, error=True)
    assert blocked["error"]["code"] == "temporal_unverified", blocked
    receipt = stop_checked(session, out, "stop-failed.json")
    bridge = receipt["processes"]["bridge"]
    assert bridge["before"] == bridge["after"] == "exited", receipt

    session.start()
    assert session.launch["launch_id"] != launch_id
    assert w.call("step", step)["status"] == "completed"
    return {"backend": info["backend"], "origin": initial, "advanced": advanced,
            "rejected_step": blocked, "new_launch_advanced": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp", required=True, type=Path)
    parser.add_argument("--expected-build", required=True)
    parser.add_argument("--fixture", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--headless", action="store_true", help="exercise the packaged offscreen renderer")
    args = parser.parse_args()
    if not __debug__:
        parser.error("run without Python optimization")
    rom = args.fixture.resolve(strict=True)
    digest = hashlib.sha256(rom.read_bytes()).hexdigest()
    assert digest == "52136350a5a5e4444624e853af113dd87b5d93df615a0bc72e56f02b547b8ef0"
    native = runpy.run_path(str(LIVE.parent / "native/psp-render-restore.py"))
    out = args.output.resolve()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_BROKER="0",
               EMUCAP_SESSION_ID=str(uuid.uuid4()))
    if args.headless:
        env["EMUCAP_PPSSPP_HEADLESS_GRAPHICS"] = "gles"
    w = Witness(out, env, args.mcp.resolve(strict=True))
    session = None
    try:
        w.process.initialize()
        build = w.call("bootstrap")["server_build"]
        assert build == args.expected_build, build
        plan = w.call("launch_plan", {"system": "psp", "content_path": str(rom)})
        if plan.get("next_action", {}).get("kind") == "review_input":
            plan = w.call("launch_plan", plan["next_action"]["then_call"]["arguments"])
        assert plan["ready_to_launch"], plan
        launch = dict(plan["preferred_launcher"]["args"], display=not args.headless, start_frozen=False, sound=False)
        session = Session(w, launch)
        result = check(w, session, out, native, display=not args.headless)
    finally:
        try:
            if session and session.launch:
                stop_checked(session, out, "stop.json")
        finally:
            w.process.close()
    (out / "result.json").write_text(json.dumps(dict(result, build=build, fixture=digest, display=not args.headless), indent=2))


if __name__ == "__main__":
    main()
