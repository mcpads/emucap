#!/usr/bin/env python3
"""Compare repeated stops to one owned observation on an original NES loop."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import sys
import time
import uuid

from support import ROOT, read_runtime_record
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

PC = 0x8200
HITS = 18


def install(link, addr=PC, *, kind="exec", pause=False, snapshot=("nesMemory:512:2",)):
    return link.call("set_breakpoint", {
        "kind": kind, "memory_type": "nesMemory", "start": addr, "end": addr,
        "pause_on_hit": pause, "snapshot": list(snapshot),
    })["id"]


def observe(revision, launch_id, bp, hits=HITS, max_frames=2):
    return dict(operation="observe_breakpoint", known_capability_revision=revision,
                arguments=dict(launch_id=launch_id, breakpoint_id=bp, hits=hits, max_frames=max_frames))


def single(link, bp):
    result = link.call("step", dict(count=2, unit="frames"))
    assert result["status"] == "interrupted" and result["reason"] == "breakpoint", result
    assert result["breakpoint_id"] == bp and result["state"] == "frozen"
    assert result["count"] == result["frame"] == 0
    return link.seconds()


def poll(link, count):
    result = link.call("poll_events")
    assert not result["dropped"] and len(result["events"]) == count, result
    return result["events"]


def normalize(event, bp, launch_id):
    assert event["breakpoint_id"] == bp and event["kind"] == "exec"
    assert event["frame"] == 0 and event["pc"] == event["regs"]["pc"] == event["address"] == PC
    assert event["snapshot"] == [{"memory_type": "nesMemory", "address": 512, "hex": "ca60"}]
    sample = event["processor_observation"].copy()
    assert sample.pop("runtime_generation") == launch_id
    assert isinstance(sample.pop("debugger_generation"), int)
    assert sample["clock"]["valid"] and sample["clock"]["domain"] == "nes.rp2a03_cycle"
    assert sample["pc"] == PC and sample["boundary"] == "cpu_callback"
    return dict(event, processor_observation=sample)


def compare(link, revision, launch_id, batch):
    warm = install(link, pause=True)
    single(link, warm)
    single(link, warm)
    start = [normalize(e, warm, launch_id) for e in poll(link, 2)]
    link.call("clear_all_breakpoints")
    bp = install(link, pause=not batch)
    if batch:
        result = link.call("debug", observe(revision, launch_id, bp))
        elapsed = [link.seconds()]
        assert result["status"] == "completed" and result["reason"] == "hit_count"
        assert result["observed_hits"] == len(result["events"]) == HITS
        assert result["stop_breakpoint_id"] == bp and not result["other_events_dropped"]
        assert result["state"] == "frozen" and result["frames_advanced"] == 0
        events = result["events"]
        poll(link, 0)
    else:
        elapsed = [single(link, bp) for _ in range(HITS)]
        events = poll(link, HITS)
    observations = start + [normalize(e, bp, launch_id) for e in events]
    clocks = [e["processor_observation"]["clock"]["value"] for e in observations]
    ordinals = [e["processor_observation"]["instruction_ordinal"] for e in observations]
    # JSR / DEX / RTS / JMP. The same code runs from mirrored RAM on every iteration.
    assert clocks == [clocks[0] + 17 * i for i in range(HITS + 2)]
    assert ordinals == [ordinals[0] + 4 * i for i in range(HITS + 2)]
    assert clocks[2] == 656 and clocks[-1] == 945 and ordinals[-1] == 106
    end = link.call("get_state", {"groups": ["cpu"]})
    halt = end["processor_observation"]
    assert halt.pop("runtime_generation") == launch_id
    assert isinstance(halt.pop("debugger_generation"), int)
    assert halt["boundary"] == "instruction_halt" and halt["instruction_ordinal"] == 107
    assert halt["clock"]["value"] == 951 and halt["pc"] == 0x1A00
    link.call("clear_all_breakpoints")
    return dict(seconds=elapsed, events=observations, final=end)


def check_limits(link, revision, launch_id, path):
    def verify_idle():
        assert link.call("status")["state"] == "frozen"
        assert not read_runtime_record(path).get("temporal_operation")

    def collect(bp, hits, budget=2):
        result = link.call("debug", observe(revision, launch_id, bp, hits, budget))
        assert result["state"] == "frozen" and result["requested_hits"] == hits
        assert result["observed_hits"] == len(result["events"])
        assert all(e["breakpoint_id"] == bp for e in result["events"])
        verify_idle()
        return result

    def refuse(request):
        before = link.call("get_state", {"groups": ["cpu"]})
        error = link.call("debug", request, error=True)
        assert error["error"]["code"] in ("bad_params", "invalid_request", "invalid_params"), error
        verify_idle()
        assert link.call("get_state", {"groups": ["cpu"]}) == before

    bp = install(link, pause=True)
    refuse(observe(revision, launch_id, bp))
    refuse(observe(revision, "stale", bp))
    refuse(observe(revision, launch_id, bp, 65))
    link.call("clear_all_breakpoints")
    refuse(observe(revision, launch_id, bp))
    too_many = install(link, snapshot=("nesMemory:512:1",) * 5)
    refuse(observe(revision, launch_id, too_many, 64))
    too_large = install(link, snapshot=("nesMemory:512:1025",))
    refuse(observe(revision, launch_id, too_large, 64))
    link.call("clear_all_breakpoints")

    # JSR reads the stack before writing the return address. RTS reads it back.
    # Both read callbacks belong to the observation, including the dummy read.
    for kind in ("write", "read"):
        bp = install(link, 0x1FF, kind=kind)
        result = collect(bp, 3)
        assert result["reason"] == "hit_count" and result["observed_hits"] == 3
        assert all(e["kind"] == kind and e["address"] == 0x1FF for e in result["events"])
        ticks = [e["processor_observation"]["clock"]["value"] for e in result["events"]]
        expected = [0, 17, 34] if kind == "write" else [0, 7, 17]
        assert [v - ticks[0] for v in ticks] == expected, ticks
        poll(link, 0)
        link.call("clear_all_breakpoints")

    never = install(link, 0x8312)
    partial = collect(never, 3, 1)
    assert partial["status"] == "interrupted" and partial["reason"] == "frame_limit"
    assert partial["frames_advanced"] == 1 and not partial["events"]
    link.call("clear_all_breakpoints")

    # Start from a known halt, then keep a pausing breakpoint in the ordinary queue.
    warm = install(link, pause=True)
    assert link.call("step", {"count": 2, "unit": "frames"})["breakpoint_id"] == warm
    link.call("clear_breakpoint", {"id": warm})
    bp = install(link, PC + 3)
    stop = install(link, pause=True)
    partial = collect(bp, 3)
    assert partial["status"] == "interrupted" and partial["reason"] == "breakpoint"
    assert partial["stop_breakpoint_id"] == stop and partial["observed_hits"] == 1
    assert [e["breakpoint_id"] for e in poll(link, 2)] == [warm, stop]
    link.call("clear_breakpoint", {"id": stop})
    assert collect(bp, 1)["reason"] == "hit_count"
    poll(link, 0)
    link.call("clear_all_breakpoints")

    # Keep a saturated ordinary queue. The selected stream remains independently bounded.
    other = install(link, PC + 3)
    assert link.call("step", {"count": 1, "unit": "frames"})["status"] == "completed"
    bp = install(link)
    full = collect(bp, 64)
    assert full["observed_hits"] == 64 and full["other_events_dropped"] > 0
    backlog = link.call("poll_events")
    assert backlog["dropped"] >= full["other_events_dropped"]
    assert backlog["events"] and all(e["breakpoint_id"] == other for e in backlog["events"])
    link.call("clear_all_breakpoints")
    cancel_observation(link, revision, launch_id, path)
    verify_idle()


def cancel_observation(link, revision, launch_id, path):
    bp = install(link, 0x8312)
    link.speed({"mode": "limited", "percent": 50})
    before = link.call("status")
    request = observe(revision, launch_id, bp, 3, 1000)
    rid = link.process.begin_request("tools/call", {"name": "debug", "arguments": request})
    try:
        limit = time.monotonic() + 10
        while time.monotonic() < limit:
            active = read_runtime_record(path).get("temporal_operation")
            if active and active["state"] == "active":
                time.sleep(1)
                assert read_runtime_record(path).get("temporal_operation") == active
                break
            time.sleep(.005)
        else:
            raise AssertionError("no durable parent")
    finally:
        link.process.notify("notifications/cancelled", {"requestId": rid})
        # A failed observation assertion still needs to drain cancellation
        # before the outer finally can ask Control to stop this generation.
        limit = time.monotonic() + 10
        while True:
            status, failed = link.call_result("status")
            if not failed:
                break
            assert status.get("error", {}).get("code") == "busy", status
            assert time.monotonic() < limit, status
            time.sleep(.02)
    assert status["runtime_instance"]["launch_id"] == launch_id and status["state"] == "frozen"
    assert 0 < status["frame"] - before["frame"] < 1000
    assert not read_runtime_record(path).get("temporal_operation")
    link.speed({"mode": "unlimited"})
    assert link.call("step", {"count": 1, "unit": "frames"})["status"] == "completed"
    link.call("clear_all_breakpoints")


def check_snes(link, revision, launch_id):
    timings, results = [], []
    for kind, memory, address in [
        ("exec", "snesMemory", 0x8009),
        ("exec", "spcMemory", 0x407),
        ("write", "spcRam", 0x20),
        ("read", "spcMemory", 0xF3),
    ]:
        bp = link.call("set_breakpoint", dict(
            kind=kind, memory_type=memory, start=address, end=address, pause_on_hit=False,
        ))["id"]
        result = link.call("debug", observe(revision, launch_id, bp, HITS, 60))
        timings.append(link.seconds())
        assert result["reason"] == "hit_count" and len(result["events"]) == HITS
        main = memory == "snesMemory"
        for event in result["events"]:
            assert event["address"] == address and event["kind"] == kind
            assert event["cpu"] == ("main" if main else "spc700")
            clock = event["processor_observation"]["clock"]
            assert clock["domain"] == ("snes.65816_cycle" if main else "snes.spc700_cycle")
        poll(link, 0)
        results.append(result)
        link.call("clear_all_breakpoints")
    return dict(seconds=timings, observations=results)


def run(args, output, batch, *, checks=False, system="nes"):
    output.mkdir(mode=0o700)
    if system == "snes":
        from snes_spc_fixture import build_fixture

        build_fixture(output)
        rom = output / "fixture.sfc"
    else:
        rom = output / "loop.nes"
        importlib.import_module("nes-wram-fetch").cartridge(rom, repeat=True)
    port = free_port()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(output / "home"),
               EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(port),
               EMUCAP_BROKER="0", EMUCAP_SESSION_ID=uuid.uuid4().hex)
    if args.native:
        env["MESEN_BIN"] = str(args.native.resolve())
    link = Witness(output, env, args.mcp.resolve())
    handle = None
    try:
        link.process.initialize()
        build = link.call("bootstrap")["server_build"]
        if args.expected_build:
            assert build == args.expected_build, build
        plan = link.call("launch_plan", dict(system=system, content_path=str(rom)))
        assert plan["ready_to_launch"], plan
        handle = link.launch_frozen(system, rom, execution_profile="repeatable")
        launch_id = handle["launch_id"]
        status = link.call("status")
        assert status["state"] == "frozen" and status["frame"] == 0
        assert not handle["display"] and status["runtime_instance"]["launch_id"] == launch_id
        host = handle["host_build"]["runtime_components_sha256"]
        assert host and status["host_build"]["runtime_components_sha256"] == host
        path = output / "home/sessions" / str(port) / "generations" / launch_id / "link.json"
        description = link.call("debug", {"operation": "describe"})
        assert "observe_breakpoint" in description["operations"]
        revision = description["capability_revision"]
        if system == "snes":
            summary = check_snes(link, revision, launch_id)
        else:
            summary = compare(link, revision, launch_id, batch)
        assert not read_runtime_record(path).get("temporal_operation")
        assert link.call("status")["state"] == "frozen"
        if checks:
            check_limits(link, revision, launch_id, path)
        print(output.name, "ms", round(sum(summary["seconds"]) * 1000, 2), flush=True)
        return dict(summary, build=build, components=host,
                    rom=hashlib.sha256(rom.read_bytes()).hexdigest())
    finally:
        try:
            if handle is not None:
                assert link.call("stop", {"launch_id": handle["launch_id"]})["stopped"]
        finally:
            link.process.close()


def main():
    if not __debug__:
        raise SystemExit("Run with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    default = "emucap-mcp.exe" if os.name == "nt" else "emucap-mcp"
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release" / default)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--expected-build")
    parser.add_argument("--snes", action="store_true", help="also check 65816 and SPC700 with WLA-DX")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    runs = []
    for i, batch in enumerate((False, True, True, False)):
        result = run(args, out / f"{i}-{'batch' if batch else 'single'}", batch, checks=i == 2)
        if runs:
            for field in ("build", "components", "rom", "events", "final"):
                assert result[field] == runs[0][field], f"different {field} at run {i}"
        runs.append(result)
    summary = dict(mcp=hashlib.sha256(args.mcp.read_bytes()).hexdigest(), runs=runs)
    if args.snes:
        summary["snes"] = run(args, out / "snes", True, system="snes")
        for field in ("build", "components"):
            assert summary["snes"][field] == runs[0][field]
    (out / "comparison.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
