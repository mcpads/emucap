#!/usr/bin/env python3
"""Exercise managed windowless Mesen with generated cartridges and optional GUI controls."""

import argparse
import hashlib
import importlib
import json
import os
import socket
import time
from contextlib import contextmanager
from pathlib import Path

from support import ROOT, McpProcess

polls = importlib.import_module("controller-polls")
REPEATABLE = {"snes", "nes", "gb", "gbc", "gg", "sms"}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def debug(call, status, operation, **arguments):
    return call(
        "debug",
        {
            "operation": operation,
            "arguments": arguments,
            "known_capability_revision": status["capability_revision"],
        },
    )


@contextmanager
def session(args, folder, rom, system, display, *, frozen=True, repeatable=None):
    folder.mkdir(mode=0o700)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        EMUCAP_PORT=str(port),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_TRACK_ROOT=str(folder / "track"),
    )
    binary = "emucap-mcp.exe" if os.name == "nt" else "emucap-mcp"
    client = McpProcess(args.bin / binary, env, stderr_path=folder / "control.log")
    try:
        client.initialize()
        boot = client.tool("bootstrap", {})
        request = {"system": "gamegear" if system in ("gg", "sms") else system, "content_path": str(rom)}
        plan = client.tool("launch_plan", request)
        assert plan["ready_to_launch"] and plan["adapter"] == "mesen2", plan
        assert plan["preferred_launcher"]["args"]["display"] is False
        if display is not None:
            request["display"] = display
        if repeatable is None:
            repeatable = frozen and system in REPEATABLE
        if repeatable:
            assert plan["start_frozen_contract"]["repeatable_initial_conditions"]
            request["execution_profile"] = "repeatable"
        launch = client.tool("launch", dict(request, sound=False, start_frozen=frozen), timeout=300)
        assert launch.get("launched") and launch.get("connected"), launch
        try:
            status = client.tool("status", {})
            assert status["runtime_instance"]["launch_id"] == launch["launch_id"]
            if repeatable:
                profile = status["recording_capability"]["repeatability"]
                assert launch["execution_profile"] == {
                    "id": profile["profile"],
                    "conditions_sha256": profile["conditions_sha256"],
                }
            assert status["server_build"] == boot["server_build"] == status["emulator_build"]
            if args.expected_build:
                assert status["server_build"] == args.expected_build
            assert launch["display"] is (display is not False)
            assert status["launch_start"]["headless"] is (display is False)
            host_home = Path(launch["emucap_home"]) / "emulators" / "mesen2"
            (settings,) = host_home.rglob("settings.json")
            preferences = json.loads(settings.read_bytes())["Preferences"]
            assert preferences.get("EnableRewind", True) is (display is not False)
            assert (
                status["host_build"]["runtime_components_sha256"]
                == launch["host_build"]["runtime_components_sha256"]
            )
            assert (
                status["execution_speed"]["mode"] == "limited" and status["execution_speed"]["percent"] == 100
            )
            if display is False:
                assert status["freeze_key"] == "off" and not status["freeze_key_armed"]
            yield client.tool, status
        finally:
            current = client.tool("status", {})["runtime_instance"]
            assert current["launch_id"] == launch["launch_id"]
            stopped = client.tool("stop", {"launch_id": current["launch_id"]})
            assert stopped["stopped"] and stopped["launch_id"] == current["launch_id"]
            assert stopped["runtime_instance"]["process_state"] == "exited"
    finally:
        client.close()


def exercise(args, rom, system, display):
    folder = rom.parent / ("gui" if display else "headless")
    bus, ram, steps, entry = polls.PROFILES[system]
    with session(args, folder, rom, system, display) as (call, start):
        assert start["state"] == "frozen" and start["launch_start"]["boundary"] == "pre_first_instruction"
        assert start["halt_savestate_safe"]
        before = start["processor_observation"]
        if system == "snes":
            assert before["pc"] == 0x8000 and before["clock"]["value"] == 0
            if not display and args.hold_seconds:
                time.sleep(args.hold_seconds)
        assert call("status", {})["processor_observation"] == before
        if entry is not None:
            # Halt at the generated program after the handheld's boot firmware.
            call(
                "set_breakpoint",
                {"kind": "exec", "memory_type": bus, "start": entry, "end": entry, "pause_on_hit": True},
            )
            call("step", {"unit": "frames", "count": 500})
            assert any(event.get("pc") == entry for event in call("poll_events", {})["events"])
            call("clear_all_breakpoints", {})

        status = call("status", {})
        state = folder / "cold.state"
        save = {"path": str(state)}
        if system == "snes":
            save["snapshot_key"] = "headless-entry"
        saved = call("save_state", save)
        assert saved["bytes"] == state.stat().st_size > 0
        first = call("step", {"unit": "instructions", "count": 1})
        assert first["count"] == 1 and first["state"] == "frozen"
        observed = call("status", {})["processor_observation"]
        at_save = status["processor_observation"]
        assert observed["instruction_ordinal"] == at_save["instruction_ordinal"] + 1
        assert call("load_state", {"path": str(state)})["state"] == "frozen"

        button = {"snes": "b", "gg": "up", "sms": "up"}.get(system, "a")
        status = call("status", {})
        restored = status["processor_observation"]
        assert restored["pc"] == at_save["pc"] and restored["clock"]["value"] == at_save["clock"]["value"]
        assert debug(call, status, "set_input", buttons=[button])["applied"]
        result = {"memory_type": bus, "address": ram, "length": 2}
        if system == "gba":
            # KEYINPUT is latched during the frame's input update. The VCOUNT
            # guest samples it once per frame and saves both bytes in EWRAM.
            assert call("step", {"unit": "frames", "count": 3})["count"] == 3
            expected = bytes.fromhex("fe03")
        else:
            assert call("step", {"unit": "instructions", "count": steps})["count"] == steps
            # These guests retain bit zero of two independent reads.
            expected = bytes([int(system in ("nes", "snes"))] * 2)
        data = call("read_memory", result)["hex"]
        assert bytes.fromhex(data) == expected, (system, data)
        debug(call, status, "set_input", buttons=[])
        assert not call("status", {})["input_override"]["engaged"]
        if system != "gba":
            # These probes store only the first two reads. Replay both from
            # the saved instruction so active-low input cannot pass on zeros.
            assert call("load_state", {"path": str(state)})["state"] == "frozen"
            assert call("step", {"unit": "instructions", "count": steps})["count"] == steps
        step = call("step", {"unit": "frames", "count": 4})
        assert step["state"] == "frozen" and step["count"] == 4
        released = call("read_memory", result)["hex"]
        neutral = bytes.fromhex("ff03") if system == "gba" else bytes([expected[0] ^ 1] * 2)
        assert bytes.fromhex(released) == neutral, (system, data, released)
        image = folder / "screen.png"
        assert call("screenshot", {"save_path": str(image)})["provenance"]["sha256"] == digest(image)

        assert call("reset", {})["reconnected"]
        status = call("status", {})
        cycle = debug(call, status, "power_cycle")
        assert cycle["reconnected"] and cycle["state"] == "running"
        live = call("status", {})
        assert live["runtime_instance"]["launch_id"] == start["runtime_instance"]["launch_id"]
        assert live["launch_start"]["headless"] is (not display)
        call("pause", {})
        assert call("step", {"unit": "instructions", "count": 1})["count"] == 1
        return {
            "build": start["server_build"],
            "components": start["host_build"]["runtime_components_sha256"],
            "guest_reads": data,
            "released_reads": released,
            "png_sha256": digest(image),
            "state_sha256": digest(state),
        }


def main():
    if not __debug__:
        raise SystemExit("Enable Python assertions to run the witness")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="fresh private run directory")
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build")
    parser.add_argument("--compare-gui", action="store_true", help="also open isolated GUI sessions")
    parser.add_argument(
        "--hold-seconds", type=int, default=0, help="keep the SNES entry frozen before checking its clock"
    )
    parser.add_argument(
        "--systems", choices=sorted(polls.PROFILES), nargs="+", default=["snes", "nes", "gg", "sms"]
    )
    for system in ["gb", "gbc", "gba"]:
        parser.add_argument(
            f"--{system}-header", type=Path, help=f"bootable .{system} cartridge header source"
        )
    args = parser.parse_args()
    if args.hold_seconds < 0:
        parser.error("--hold-seconds must be nonnegative")
    for system in args.systems:
        if system in ("gb", "gbc", "gba") and not getattr(args, f"{system}_header"):
            parser.error(f"{system} requires --{system}-header")
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True)
    for system in args.systems:
        folder = root / system
        folder.mkdir(mode=0o700)
        rom = folder / ("probe.sfc" if system == "snes" else f"probe.{system}")
        if system == "gba":
            importlib.import_module("portable-input-guests").fixture(system, rom, args.gba_header)
        else:
            polls.cartridge(system, rom, getattr(args, f"{system}_header", None))
        result = {"headless": exercise(args, rom, system, False)}
        if args.compare_gui:
            result["gui"] = exercise(args, rom, system, True)
            for key in ["build", "components", "guest_reads", "released_reads"]:
                assert result["headless"][key] == result["gui"][key], (system, key)
            if system in REPEATABLE:
                for key in ["png_sha256", "state_sha256"]:
                    assert result["headless"][key] == result["gui"][key], (system, key)
        if system == "snes":
            for mode in [False, None] if args.compare_gui else [False]:
                with session(
                    args, folder / ("default" if mode is None else "running"), rom, system, mode, frozen=False
                ) as (call, status):
                    assert status["state"] == "running" and not status["launch_start"]["controlled"]
                    call("pause", {})
                    assert call("status", {})["state"] == "frozen"
        (folder / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(f"{system} passed, build {result['headless']['build']}", flush=True)


if __name__ == "__main__":
    main()
