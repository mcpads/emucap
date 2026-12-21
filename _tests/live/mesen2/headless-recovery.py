#!/usr/bin/env python3
"""Exercise SNES headless reconnects, pause/resume and optional loss of the private test host."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

from snes_spc_fixture import build_port_fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from support import read_runtime_record


def wait_status(w, launch, *, exited=False):
    deadline = time.monotonic() + 30
    while True:
        status = w.call("status")
        assert status["listening_port"] == launch["port"], "controller attached to a different port"
        runtime = status["runtime_instance"]
        assert runtime["launch_id"] == launch["launch_id"] and runtime["emulator_pid"] == launch["pid"]
        if exited and runtime["process_state"] == "exited" and not status["connected"]:
            return status
        if not exited and status["connected"]:
            assert runtime["process_state"] == "alive"
            assert status["continuity"]["runtime_binding"]["state"] == "bound"
            assert status["launch_start"]["headless"] and status["state"] == "frozen"
            assert (
                status["server_build"] == status["emulator_build"] == launch["runtime_instance"]["build"]
            )
            for key in (
                "commit",
                "host_api",
                "binary_sha256",
                "patchset_sha256",
                "runtime_components_sha256",
            ):
                assert status["host_build"][key] == launch["host_build"][key]
            return status
        if time.monotonic() >= deadline:
            raise AssertionError(status["continuity"])
        time.sleep(0.1)


def interrupt_host(w, launch, home, rom):
    # Only the detached session leader just launched from this private home.
    # Never accept a PID, session directory or content path from the command line.
    pid = launch["pid"]
    session = home / "sessions" / str(launch["port"])
    generation = session / "generations" / launch["launch_id"]
    if not __debug__ or pid <= 1 or generation != Path(launch["emucap_home"]):
        raise RuntimeError("cannot identify the private test host")
    fd = os.pidfd_open(pid) if hasattr(os, "pidfd_open") else None
    try:
        wait_status(w, launch)
        current = json.loads((session / "current.json").read_bytes())
        assert current["launch_id"] == launch["launch_id"] and current["emulator"]["pid"] == pid
        command = subprocess.check_output(["ps", "-ww", "-p", str(pid), "-o", "command="], text=True)
        assert str(generation / "emulators" / "mesen2") in command and str(rom) in command
        assert os.getsid(pid) == os.getpgid(pid) == pid
        if fd is None:
            os.kill(pid, signal.SIGKILL)
        else:
            signal.pidfd_send_signal(fd, signal.SIGKILL)
    finally:
        if fd is not None:
            os.close(fd)


def step(w, count=1, unit="instructions"):
    result = w.call("step", dict(count=count, unit=unit))
    assert result["count"] == count and result["status"] == "completed" and result["state"] == "frozen"


def observe(w, launch, name):
    status = wait_status(w, launch)
    assert status["halt_savestate_safe"], status["reason"]
    cpu = status["processor_observation"]
    image = w.out / f"{launch['launch_id']}-{name}.png"
    png = w.call("screenshot", dict(save_path=str(image)))["provenance"]["sha256"]
    assert png == hashlib.sha256(image.read_bytes()).hexdigest()
    ram = w.call("read_memory", dict(memory_type="snesWorkRam", address=0, length=2))
    return dict(
        pc=cpu["pc"],
        cycles=cpu["clock"]["value"],
        master=cpu["master_clock"],
        ram=ram["hex"],
        screen=png,
    )


def replay(w, launch, state, expected):
    loaded = w.call("load_state", dict(path=str(state)))
    assert loaded["state"] == "frozen"
    restored = observe(w, launch, "restored")
    assert restored == expected, (restored, expected)
    step(w, 12, "frames")
    step(w)
    result = observe(w, launch, "replayed")
    assert result["cycles"] > expected["cycles"] and result["ram"] != expected["ram"]
    return result


def interrupt_step(w, launch, reconnect, *, observation=False):
    """Lose only the test controller after durable admission, before completion."""
    tool = dict(name="step", arguments=dict(unit="frames", count=2400))
    name = "step"
    if observation:
        name = "observation"
        # Our synthetic loop never executes this address.
        w.speed({"mode": "limited", "percent": 50})
        bp = w.call("set_breakpoint", dict(kind="exec", memory_type="snesMemory",
                                           start=0x9000, end=0x9000, pause_on_hit=False))
        desc = w.call("debug", {"operation": "describe"})
        assert "observe_breakpoint" in desc["operations"]
        tool = dict(name="debug", arguments=dict(
            operation="observe_breakpoint", known_capability_revision=desc["capability_revision"],
            arguments=dict(launch_id=launch["launch_id"], breakpoint_id=bp["id"],
                           hits=2, max_frames=2400)))
    initial = wait_status(w, launch)
    path = Path(launch["emucap_home"]) / "link.json"
    before = read_runtime_record(path)
    controller = w.process.process
    assert not before.get("temporal_operation")
    assert before["lease"]["holder"]["pid"] == controller.pid
    w.process.begin_request("tools/call", tool)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        record = read_runtime_record(path)
        active = record.get("temporal_operation")
        if active:
            break
        time.sleep(0.001)
    else:
        raise AssertionError("no durable step admission before deadline")
    assert active["state"] == "active"
    assert record["launch_id"] == active["key"]["runtime"] == launch["launch_id"]
    assert record["lease"]["holder"] == active["holder"] == before["lease"]["holder"]
    assert record["last_status"] == before["last_status"]
    assert controller.poll() is None
    if observation:
        time.sleep(1)
        assert read_runtime_record(path)["temporal_operation"] == active
    replacement = reconnect(name + "-loss", abrupt=True)
    status = wait_status(replacement, launch)
    # Status observes the previous controller's exit without claiming its lease.
    lease = status["runtime_instance"]["lease"]
    assert lease["state"] == "available" and lease["holder_pid"] == controller.pid, lease
    recovered = read_runtime_record(path)
    assert recovered["lease"] == record["lease"]
    assert recovered["temporal_operation"] == active
    if observation:
        assert 0 < status["frame"] - initial["frame"] < 2400
        refused = replacement.call("debug", tool["arguments"], error=True)
        assert refused["error"]["code"] == "temporal_quarantined", refused
    blocked = replacement.call("step", dict(unit="frames", count=1), error=True)
    assert blocked["error"]["code"] == "temporal_quarantined", blocked
    after = wait_status(replacement, launch)
    assert after["frame"] == status["frame"]
    assert after["processor_observation"] == status["processor_observation"]
    assert read_runtime_record(path)["temporal_operation"] == active
    print(f"replacement controller retained the interrupted {name} and refused another step", flush=True)
    return dict(frame=after["frame"], blocked=blocked["error"]["code"])


def interrupt_recording(w, launch, output, reconnect, phase):
    """Crash only the writer, then verify reconciliation on the first live status."""
    output.mkdir(mode=0o700)
    capsule = Path(launch["emucap_home"]) / "capture.json"
    assert not capsule.exists()

    def request(status, origin, frames):
        return dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=dict(
                origin=origin, frames=frames, event_classes=["frame_boundary"], output_root=str(output)
            ),
        )

    start = wait_status(w, launch)
    total_frames = 2400
    warmup = total_frames - 3 if phase == "warmup" else 0
    arguments = request(start, "reset_release", total_frames - warmup)
    if warmup:
        arguments["arguments"]["warmup_frames"] = warmup
    expected = "armed" if warmup else "recording"
    w.process.begin_request("tools/call", dict(name="debug", arguments=arguments))
    deadline = time.monotonic() + 20
    while True:
        if capsule.exists():
            active = read_runtime_record(capsule)
            assert active["launch_id"] == launch["launch_id"]
            progress = active.get("progress") or {}
            if active["state"] == expected and progress.get("frames"):
                if warmup:
                    assert 0 < progress["frames"] < warmup
                    break
                if progress.get("events"):
                    break
            assert active["state"] not in ("published", "publication_failed"), active["state"]
        assert time.monotonic() < deadline, "no recording progress before controller loss"
        time.sleep(0.01)

    staging = Path(active["staging_path"])
    assert staging.parent == output and staging.is_dir()
    identity = staging.stat()
    replacement = reconnect("recording-loss", abrupt=True)
    status = wait_status(replacement, launch)
    closed = read_runtime_record(capsule)
    assert closed["capture_id"] == active["capture_id"]
    assert closed["state"] == "publication_failed", status.get("recording_recovery")
    assert not status.get("recording_recovery") and not status["recording"]["active"]
    assert status["recording"]["last"]["capture_id"] == active["capture_id"]
    terminal = closed["terminal"]
    if warmup:
        first_observation = progress["frame"] + warmup - progress["frames"]
        assert terminal["final_frame"] < first_observation
    assert terminal["final_execution_state"] == "frozen" and terminal["cleanup"]["sink"] == "released"
    assert terminal["publication"] == "failed" and terminal["integrity"] == "unverifiable"
    assert not terminal.get("bundle_path") and not terminal.get("manifest_sha256")
    assert not staging.exists() and not Path(active["destination_path"]).exists()
    (quarantined,) = output.glob(f".{active['capture_id']}.invalid-*")
    assert os.path.samestat(identity, quarantined.stat())
    # Prove that the same guest can advance. A relative step does not
    # establish a parked scheduler boundary for another recording.
    assert status["frame"] == terminal["final_frame"]
    step(replacement, 1, "frames")
    advanced = wait_status(replacement, launch)
    assert advanced["frame"] == status["frame"] + 1

    # Start a distinct recording from reset in the isolated fixture. Only
    # its completed first window can justify the continuation tested here.
    windows = []
    for origin in ("reset_release", "next_frame_boundary"):
        retry = replacement.call("debug", request(advanced, origin, 3))
        assert retry["integrity"] == "complete" and retry["frames"] == 3 and not retry["dropped"]
        raw = (Path(retry["bundle_path"]) / "manifest.json").read_bytes()
        assert hashlib.sha256(raw).hexdigest() == retry["manifest_sha256"]
        manifest = json.loads(raw)
        assert manifest["runtime"]["launch_id"] == launch["launch_id"]
        assert manifest["capture_id"] == retry["capture_id"] != active["capture_id"]
        scope = manifest["scope"]
        assert scope["origin"] == origin and scope["f_end"] == scope["f_start"] + 3
        if windows:
            assert windows[-1]["f_end"] == scope["f_start"]
            assert windows[-1]["capture_id"] != retry["capture_id"]
        published = read_runtime_record(capsule)
        assert published["state"] == "published" and published["capture_id"] == retry["capture_id"]
        windows.append(
            dict(capture_id=retry["capture_id"], manifest_sha256=retry["manifest_sha256"], **scope)
        )
        advanced = wait_status(replacement, launch)
    print(
        "abandoned recording quarantined, same host recorded two adjacent windows from reset", flush=True
    )
    return dict(
        state=active["state"],
        progress=progress,
        abandoned=active["capture_id"],
        terminal_frame=terminal["final_frame"],
        quarantine=quarantined.name,
        windows=windows,
    )


def run(args, out):
    # Keep the CPU dispatching between frame halts. WAI idle stops cannot save state.
    build_port_fixture(
        out, bytes.fromhex("2f fe"), "  rep #$20\n  stz $00\nLoop:\n  inc $00\n  bra Loop"
    )
    rom = out / "fixture.sfc"
    state = out / "checkpoint.mss"
    home = out / "home"
    # A process without a stable controller identity cannot inherit a live generation.
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(home),
        EMUCAP_TRACK_ROOT=str(out / "track"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_SESSION_ID=uuid.uuid4().hex,
        EMUCAP_BROKER="0",
    )
    env.pop("MESEN_BIN", None)
    report = dict(
        launches=[], reconnects=[], content_sha256=hashlib.sha256(rom.read_bytes()).hexdigest()
    )
    launch = None
    w = None

    def connect(name):
        nonlocal w
        folder = out / name
        folder.mkdir(mode=0o700)
        w = Witness(folder, env, args.bin / "emucap-mcp")
        w.process.initialize()
        build = w.call("bootstrap")["server_build"]
        assert build == report.setdefault("build", build)
        if args.expected_build:
            assert build == args.expected_build, build

    def start():
        nonlocal launch
        request = dict(system="snes", content_path=str(rom))
        plan = w.call("launch_plan", request)
        assert plan["ready_to_launch"] and plan["adapter"] == "mesen2", plan
        result = w.call(
            "launch", dict(request, display=False, sound=False, execution_profile="repeatable")
        )
        launch = result
        assert launch["launched"] and launch["connected"] and not launch["display"]
        assert launch["execution_profile"]["id"] == "mesen_snes_repeatable"
        report["launches"].append(launch["launch_id"])
        status = wait_status(w, launch)
        assert status["server_build"] == report["build"]
        assert status["processor_observation"]["pc"] == 0x8000
        components = launch["host_build"]["runtime_components_sha256"]
        assert components == report.setdefault("components", components)

    def reconnect(name, *, abrupt):
        nonlocal w
        controller = w.process
        w = None
        controller.close(abrupt=abrupt)
        connect(name)
        return w

    def reattach(name, *, abrupt):
        before = wait_status(w, launch)
        visible = observe(w, launch, "before-detach")
        reconnect(name, abrupt=abrupt)
        after = wait_status(w, launch)
        assert before["frame"] == after["frame"]
        assert before["processor_observation"] == after["processor_observation"]
        attached = observe(w, launch, "after-attach")
        assert visible == attached, (visible, attached)
        report["reconnects"].append(dict(controller=name, frame=after["frame"], **visible))
        step(w)
        print(name, "same frozen host, step passed", flush=True)

    try:
        connect("initial")
        start()
        step(w, 12, "frames")
        step(w)
        checkpoint = observe(w, launch, "checkpoint")
        saved = w.call("save_state", dict(path=str(state), snapshot_key="recovery"))
        assert saved["bytes"] == state.stat().st_size > 0
        report["checkpoint"] = checkpoint
        report["save_sha256"] = hashlib.sha256(state.read_bytes()).hexdigest()
        reattach("normal", abrupt=False)
        paused = wait_status(w, launch)
        w.call("resume")
        deadline = time.monotonic() + 10
        while True:
            live = w.call("status")
            assert (
                live["state"] == "running"
                and live["runtime_instance"]["launch_id"] == launch["launch_id"]
            )
            if live["frame"] > paused["frame"]:
                break
            assert time.monotonic() < deadline, "resume did not advance"
            time.sleep(0.05)
        w.call("pause")
        report["frames_resumed"] = wait_status(w, launch)["frame"] - paused["frame"]
        assert report["frames_resumed"] > 0
        step(w)
        reattach("controller-loss", abrupt=True)
        reference = replay(w, launch, state, checkpoint)
        report["replay"] = reference
        if args.interrupt_recording:
            report["recording"] = interrupt_recording(
                w, launch, out / "captures", reconnect, args.interrupt_recording
            )
        for phase in ("step", "observation"):
            if not getattr(args, "interrupt_" + phase):
                continue
            report[phase + "_loss"] = interrupt_step(w, launch, reconnect, observation=phase == "observation")
            old = launch["launch_id"]
            stopped = w.call("stop", dict(launch_id=old))
            assert stopped["stopped"] and stopped["runtime_instance"]["process_state"] == "exited"
            launch = None
            start()
            assert launch["launch_id"] != old
            step(w)
            print("new generation advanced after explicit stop", flush=True)
        if args.simulate_host_exit:
            old = launch["launch_id"]
            interrupt_host(w, launch, home, rom)
            lost = wait_status(w, launch, exited=True)
            context = w.call("get_failure_context")
            for view in (lost, context):
                continuity = view["continuity"]
                assert continuity["transport"]["state"] == "disconnected"
                assert continuity["execution"]["state"] == "unknown"
                assert continuity["evidence"]["state"] != "exact"
            report["loss"] = context["continuity"]
            report["lost_process"] = lost["runtime_instance"]["process_state"]
            print("test host exited, guest execution unknown", flush=True)
            start()
            assert launch["launch_id"] != old
            stale = w.call("stop", dict(launch_id=old), error=True)
            assert not stale["stopped"] and stale["launch_id"] == old
            assert stale["runtime_instance"]["launch_id"] == launch["launch_id"]
            report["stale_stop_rejected"] = True
            report["recovered"] = replay(w, launch, state, checkpoint)
            assert report["recovered"] == reference, (report["recovered"], reference)
            print("new generation rejected stale stop and reproduced the checkpoint replay", flush=True)
    finally:
        try:
            if launch:
                if w is None:
                    connect("cleanup")
                stopped = w.call("stop", dict(launch_id=launch["launch_id"]))
                assert stopped["stopped"] and stopped["launch_id"] == launch["launch_id"]
                assert stopped["runtime_instance"]["process_state"] == "exited"
                report["stopped"] = True
        finally:
            if w is not None:
                w.process.close()
    return report


def main():
    if not __debug__ or os.name != "posix":
        raise SystemExit("Run on Unix with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--interrupt-step",
        action="store_true",
        help="lose this test's controller during an admitted step and verify quarantine before restart",
    )
    parser.add_argument(
        "--interrupt-observation",
        action="store_true",
        help="lose the controller during breakpoint collection and verify quarantine before restart",
    )
    parser.add_argument(
        "--interrupt-recording",
        nargs="?",
        choices=("recording", "warmup"),
        const="recording",
        help="lose the test controller during recording or warmup, then verify recovery from reset",
    )
    parser.add_argument(
        "--simulate-host-exit",
        action="store_true",
        help="also interrupt this test's isolated Mesen process and restore in a fresh launch",
    )
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, mode=0o700)
    report = run(args, out)
    (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
