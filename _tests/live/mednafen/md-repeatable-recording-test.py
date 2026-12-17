#!/usr/bin/env python3
"""Prove that repeatable MD recording restores its producer-owned initial state."""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


LIVE_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LIVE_ROOT / "mesen2"))

from support import McpProcess, ROOT  # noqa: E402
from recording_events import check_frame_sequence, normalized_events


PROFILE = "mednafen_md_repeatable"
PROFILE_CONDITIONS = "c2e0f5529d92090521831109ff2e757f48140234c2f145651c790f0e41ef6d69"


def free_port() -> int:
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    port = listener.getsockname()[1]
    listener.close()
    return port


def record_window_call(status: dict, output_root: Path, movie: Path, frames: int = 2) -> dict:
    revision = status.get("capability_revision")
    if not isinstance(revision, str) or not revision:
        raise RuntimeError(f"status has no capability revision: {status}")
    return {
        "operation": "record_window",
        "known_capability_revision": revision,
        "arguments": {
            "output_root": str(output_root),
            "frames": frames,
            "origin": "reset_release",
            "input_path": str(movie),
            "event_classes": ["frame_boundary", "frame_completed"],
            "require_repeatable": True,
        },
    }


def require_repeatable_status(status: dict, conditions: str) -> None:
    if status.get("state") != "frozen":
        raise RuntimeError(f"controlled launch did not return frozen: {status}")
    start = status.get("launch_start", {})
    if not start.get("controlled") or start.get("boundary") != "pre_first_instruction":
        raise RuntimeError(f"controlled entry boundary is absent: {start}")
    repeatability = status.get("recording_capability", {}).get("repeatability", {})
    expected = {
        "profile": PROFILE,
        "conditions_sha256": conditions,
        "origins": ["reset_release"] if conditions == PROFILE_CONDITIONS else ["reset_release", "external_save_alignment"],
        "requires_input_movie": True,
    }
    if repeatability != expected:
        raise RuntimeError(f"repeatability capability differs: {repeatability}")


def read_ram(mcp: McpProcess) -> str:
    result = mcp.tool(
        "read_memory", {"memory_type": "ram", "address": 0, "length": 256}
    )
    value = result.get("hex")
    if not isinstance(value, str) or len(value) != 512:
        raise RuntimeError(f"unexpected MD RAM response: {result}")
    return value


def mutate_ram(mcp: McpProcess, current: str) -> str:
    replacement = f"{int(current[:2], 16) ^ 0xFF:02x}"
    mcp.tool(
        "write_memory",
        {"memory_type": "ram", "address": 0, "hex": replacement},
    )
    changed = read_ram(mcp)
    if changed[:2].lower() != replacement:
        raise RuntimeError("the deliberate between-recording RAM mutation did not land")
    return replacement


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--rom", required=True)
    parser.add_argument("--binary")
    parser.add_argument("--mcp-binary")
    parser.add_argument("--expected-server-build", help="Exact audited candidate identity; defaults to the current clean commit")
    parser.add_argument("--output", type=Path, help="Retain private recording artifacts in a new directory")
    parser.add_argument("--wall-delay", type=float, default=0.75)
    parser.add_argument("--frames", type=int, default=2)
    parser.add_argument("--sound", action="store_true")
    parser.add_argument("--display", action="store_true")
    parser.add_argument("--paces", type=int, nargs="*", default=[],
                        help="Additional recording rates in percent; 0 selects unlimited")
    args = parser.parse_args()
    assert all(0 <= rate <= 10000 for rate in args.paces)
    assert 1 <= args.frames <= 300

    rom = Path(args.rom).resolve()
    binary = (
        Path(args.binary).resolve()
        if args.binary
        else (ROOT / "adapters/mednafen/work/mednafen/src/mednafen").resolve()
    )
    mcp_binary = (
        Path(args.mcp_binary).resolve()
        if args.mcp_binary
        else (ROOT / "target/release/emucap-mcp").resolve()
    )
    for label, path in (("ROM", rom), ("Mednafen", binary), ("release MCP", mcp_binary)):
        if not path.is_file():
            raise SystemExit(f"{label} not found: {path}")

    if args.output:
        args.output = args.output.resolve()
        args.output.mkdir(parents=True, exist_ok=False)
    workspace = (contextlib.nullcontext(str(args.output)) if args.output else
                 tempfile.TemporaryDirectory(prefix="emucap-mednafen-md-repeatable-"))
    with workspace as temp:
        home = Path(temp)
        output_root = home / "bundles"
        output_root.mkdir()
        movie = home / "empty.movie"
        movie.write_text("".join(f"{frame}:\n" for frame in range(args.frames)))
        env = os.environ.copy()
        env.update(
            {
                "EMUCAP_EMU_HOME": str(home),
                "EMUCAP_PORT": str(free_port()),
                "EMUCAP_REPO_ROOT": str(ROOT),
                "EMUCAP_SESSION_ID": "mednafen-md-repeatable-test",
                "MEDNAFEN_BIN": str(binary),
            }
        )
        mcp = McpProcess(mcp_binary, env)
        try:
            mcp.initialize()
            bootstrap = mcp.tool("bootstrap", {})
            source_revision = args.expected_server_build or subprocess.check_output(
                ["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, text=True
            ).strip()
            if bootstrap.get("server_build") != source_revision:
                raise RuntimeError(
                    "release MCP does not identify the expected source: "
                    f"server={bootstrap.get('server_build')} source={source_revision}"
                )

            launched = mcp.tool(
                "launch",
                {
                    "content_path": str(rom),
                    "system": "md",
                    "name": "md-repeatable-state-restore",
                    "display": args.display,
                    "sound": args.sound,
                    "execution_profile": "repeatable",
                },
                timeout=60,
            )
            if not launched.get("launched") or not launched.get("connected"):
                raise RuntimeError(f"repeatable launch failed: {launched}")
            launch_id = launched["launch_id"]
            identity = launched.get("runtime_instance", {}).get("execution_profile", {})
            conditions = launched["host_build"].get("md_repeatable_conditions_sha256", PROFILE_CONDITIONS)
            if identity != {"id": PROFILE, "conditions_sha256": conditions}:
                raise RuntimeError(f"runtime execution identity differs: {identity}")

            try:
                status = mcp.tool("status", {})
                require_repeatable_status(status, conditions)
                (home / "identity.json").write_text(json.dumps({
                    "launch": launched, "status": status,
                    "sha256": {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
                               for p in (binary, mcp_binary)},
                }, indent=2))
                entry_frame = status.get("frame")
                time.sleep(args.wall_delay)
                delayed = mcp.tool("status", {})
                if delayed.get("state") != "frozen" or delayed.get("frame") != entry_frame:
                    raise RuntimeError(f"wall delay became guest time: {status} -> {delayed}")

                first = mcp.tool(
                    "debug", record_window_call(delayed, output_root, movie, args.frames), timeout=90
                )
                first_events, first_event_hash = normalized_events(Path(first["bundle_path"]))
                first_ram = read_ram(mcp)
                replacement = mutate_ram(mcp, first_ram)

                status = mcp.tool("status", {})
                second = mcp.tool(
                    "debug", record_window_call(status, output_root, movie, args.frames), timeout=90
                )
                second_events, second_event_hash = normalized_events(Path(second["bundle_path"]))
                second_ram = read_ram(mcp)
                if first_events != second_events:
                    raise RuntimeError("normalized recording events differed after state restore")
                if first_ram != second_ram:
                    raise RuntimeError("post-window RAM differed after repeatable state restore")
                terminal = mcp.tool("status", {})
                if terminal.get("state") != "frozen":
                    raise RuntimeError(f"recording did not finish frozen: {terminal}")
                check_frame_sequence(first_events, args.frames)
                pace_runs = []
                for rate in args.paces:
                    policy = ({"mode": "limited", "percent": rate} if rate else
                              {"mode": "unlimited"})
                    status = mcp.tool("status", {})
                    changed = mcp.tool("debug", {
                        "operation": "execution_speed",
                        "known_capability_revision": status["capability_revision"],
                        "arguments": policy,
                    })
                    effective = changed["execution_speed"]
                    assert all(effective.get(k) == v for k, v in policy.items()), changed
                    mutate_ram(mcp, read_ram(mcp))
                    before = mcp.tool("status", {})
                    recorded = mcp.tool("debug", record_window_call(before, output_root, movie, args.frames), timeout=90)
                    events, event_hash = normalized_events(Path(recorded["bundle_path"]))
                    after = mcp.tool("status", {})
                    current_ram = read_ram(mcp)
                    row = dict(policy=policy, effective=effective, recording=recorded,
                               event_count=len(events), event_sha256=event_hash,
                               events_match=events == first_events, ram_matches=current_ram == first_ram,
                               terminal=after)
                    pace_runs.append(row)
                    (home / "pacing.json").write_text(json.dumps(pace_runs, indent=2))
                    assert row["events_match"] and row["ram_matches"], row
                    assert after["state"] == "frozen"
                    assert after["execution_speed"] == before["execution_speed"]
            finally:
                stopped = mcp.tool("stop", {"launch_id": launch_id}, timeout=20)
                (home / "repeatable-stop.json").write_text(json.dumps(stopped, indent=2))

            ordinary = mcp.tool(
                "launch",
                {
                    "content_path": str(rom),
                    "system": "md",
                    "name": "md-ordinary-regression",
                    "display": False,
                },
                timeout=60,
            )
            ordinary_id = ordinary["launch_id"]
            try:
                ordinary_status = mcp.tool("status", {})
                if ordinary.get("state") != "running" or ordinary_status.get("state") != "running":
                    raise RuntimeError(f"ordinary launch stopped returning running: {ordinary}")
                if ordinary_status.get("recording_capability", {}).get("repeatability") is not None:
                    raise RuntimeError("ordinary launch advertised opt-in repeatability")
            finally:
                stopped = mcp.tool("stop", {"launch_id": ordinary_id}, timeout=20)
                (home / "ordinary-stop.json").write_text(json.dumps(stopped, indent=2))

            print(
                json.dumps(
                    {
                        "ok": True,
                        "server_build": bootstrap.get("server_build"),
                        "profile": PROFILE,
                        "conditions_sha256": conditions,
                        "normalized_events_sha256": first_event_hash,
                        "event_hashes_equal": first_event_hash == second_event_hash,
                        "post_window_ram_sha256": hashlib.sha256(bytes.fromhex(first_ram)).hexdigest(),
                        "between_recording_mutation": replacement,
                        "terminal_state": "frozen",
                        "ordinary_launch_state": "running",
                        "pacing_runs": len(pace_runs),
                    },
                    separators=(",", ":"),
                )
            )
            return 0
        finally:
            mcp.close()


if __name__ == "__main__":
    raise SystemExit(main())
