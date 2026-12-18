#!/usr/bin/env python3
"""Check controller release across Control exits and the host recording policy.

Requires qemu-img, the pinned xemu package and a built core. The reset program,
disk, EEPROM and DVD are generated locally. Only test-owned clients are closed.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import uuid

from instruction_count import ROOT, Witness, fixture, free_port

EXE = ".exe" if os.name == "nt" else ""


def check(args, folder, profile):
    folder.mkdir()
    template = folder / "empty.qcow2"
    subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", template, "8G"], check=True)
    firmware, disc = fixture(folder, template)
    (firmware / "xemu_eeprom.bin").write_bytes(bytes(256))
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_SESSION_ID=uuid.uuid4().hex,
        EMUCAP_BROKER="1" if args.broker else "0",
        EMUCAP_BROKER_MANAGED="1" if args.broker else "0",
        EMUCAP_PORT=str(free_port()),
        EMUCAP_XEMU_FIRMWARE=str(firmware),
        EMUCAP_XEMU_QUALIFICATION_SHIFT="3",
        EMUCAP_XEMU_BRIDGE_BIN=str(args.bin / ("emucap-xemu-bridge" + EXE)),
        EMUCAP_XEMU_BIN=str(args.native),
    )
    env.pop("EMUCAP_NAME", None)
    if not args.broker:
        return run_clients(args, folder, profile, disc, env)

    # Use the same dedicated-broker setup as the openMSX recovery witness.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "openmsx"))
    from mcp_broker_capabilities import close_broker, start_broker

    env["EMUCAP_BROKER_SESSION_PORT"] = str(free_port())
    while env["EMUCAP_BROKER_SESSION_PORT"] == env["EMUCAP_PORT"]:
        env["EMUCAP_BROKER_SESSION_PORT"] = str(free_port())
    with (folder / "broker.log").open("w") as log:
        broker = start_broker(args.broker, env, log)
        try:
            return run_clients(args, folder, profile, disc, env)
        finally:
            close_broker(broker)


def run_clients(args, folder, profile, disc, env):
    def connect(label):
        work = folder / label
        work.mkdir()
        witness = Witness(work, env, args.bin / ("emucap-mcp" + EXE))
        try:
            witness.process.initialize()
            witness.call("bootstrap", {"include": ["runtimes"]})
            return witness
        except BaseException:
            witness.process.close()
            raise

    w = connect("initial")
    launch_id = None
    cases = []
    try:
        if profile == "instruction_recording" and sys.platform != "darwin":
            # The hidden Xbox TCG recording profile is published only for macOS.
            # Exercise the real launch boundary before accepting that limitation.
            reply, failed = w.call_result("launch", dict(
                system="xbox", content_path=str(disc.resolve()), display=False,
                sound=False, start_frozen=True, execution_profile=profile,
            ))
            launch_id = reply.get("launch_id")
            assert failed and reply.get("launched") is False and not launch_id, reply
            assert reply.get("adapter") == "xemu" and reply.get("system") == "xbox", reply
            assert "instruction_recording" in reply["reason"] and "Xbox (macOS)" in reply["reason"], reply
            return {"unsupported_profile_rejected": True, "host": sys.platform}

        launch = w.launch_frozen("xbox", disc, execution_profile=profile)
        launch_id = launch["launch_id"]
        assert Path(launch["bridge"]).samefile(env["EMUCAP_XEMU_BRIDGE_BIN"])
        assert args.native.samefile(launch["binary"])
        status = w.call("status")
        assert ("record_window" in status["methods"]) == bool(profile)
        for abrupt in (False, True):
            assert status["state"] == "frozen" and status["input_override"]["ownership"] == "native"
            control = {"buttons": ["a"]} if not abrupt else {"buttons": [], "axes": {"left_x": 123}}
            w.call("debug", {
                "operation": "set_input",
                "known_capability_revision": status["capability_revision"],
                "arguments": control,
            })
            held = w.call("status")["input_override"]
            assert held["engaged"] and held["ownership"] == "emucap", held

            # No request is in flight and no explicit button release is sent.
            previous, w = w, None
            previous.process.close(abrupt=abrupt)
            w = connect("abrupt" if abrupt else "orderly")
            status = w.call("status")
            if not status["connected"]:
                joined = w.call("reattach", {"launch_id": launch_id})
                assert joined["reattached"], joined
                status = w.call("status")
            assert status["connected"] and status["runtime_instance"]["launch_id"] == launch_id
            released = status["input_override"]
            assert not released["engaged"] and released["ownership"] == "native", released
            assert w.call("step", {"unit": "instructions", "count": 1})["status"] == "completed"
            cases.append({"abrupt": abrupt, "ownership": released["ownership"]})
            status = w.call("status")
        return {"server_build": status["server_build"], "cases": cases}
    finally:
        if w is None:
            w = connect("cleanup")
        try:
            if launch_id:
                result = w.call("stop", {"launch_id": launch_id})
                assert result["stopped"] and result["launch_id"] == launch_id, result
                assert result["processes"]["completed"], result
        finally:
            w.process.close()


def main():
    if not __debug__:
        raise SystemExit("Run with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--bin", type=Path)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--broker", type=Path, help="start a dedicated emucap-broker for each profile")
    args = parser.parse_args()
    args.repo = args.repo.resolve(strict=True)
    args.bin = (args.bin or args.repo / "target/release").resolve(strict=True)
    args.native = args.native.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="xbox-controls-") as scratch:
        for profile in (None, "instruction_recording"):
            label = profile or "default"
            report = check(args, Path(scratch) / label, profile)
            print(json.dumps({"profile": label, "broker": bool(args.broker), **report}), flush=True)


if __name__ == "__main__":
    main()
