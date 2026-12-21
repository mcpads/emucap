#!/usr/bin/env python3
"""Verify a controlled direct-executable boot or an explicit optical boot rejection."""

import argparse
import os
import json
import struct
from pathlib import Path

from record_window import (
    BLOCK,
    FENCE,
    ROOT,
    Witness,
    free_port,
    dump,
    verify_trace,
)
from instruction_breakpoints import file_word

LAUNCH_FENCE = "dolphin_ppc_launch_fence"


def check(args):
    out = args.output.resolve()
    out.mkdir(parents=True)
    content = args.content.resolve(strict=True)
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(args.repo.resolve()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    w = Witness(
        out,
        env,
        binary=args.bin / ("emucap-mcp.exe" if os.name == "nt" else "emucap-mcp"),
    )
    session = None
    try:
        w.process.initialize()
        launch = dict(
            content_path=str(content),
            system=args.system,
            execution_profile="instruction_recording",
            start_frozen=True,
            display=False,
            sound=False,
        )
        result, error = w.call_result("launch", launch)
        if args.disc:
            assert "optical boot executes guest apploader" in json.dumps(result), result
            assert not result.get("launched")
            dump(out / "result.json", {"optical_entry_refusal": result})
            return
        session = result
        assert not error and session.get("launched") and session["state"] == "frozen", (
            result
        )
        status = w.call("status")
        entry = status["launch_start"]
        assert entry["controlled"] and entry["boot"] == "hle_direct_executable", entry
        assert status["frame"] == 0
        with content.open("rb") as f:
            header = f.read(256)
        off = 24 if header[:4] == b"\x7fELF" else 224
        pc = struct.unpack_from(">I", header, off)[0]
        assert pc == entry["entry_pc"]
        state = w.call("get_state")
        assert state["next_dispatch_ordinal"] == 0 and state["state"]["cpu.pc"] == pc

        def capture(first, frames=1, *, expect_refusal=False):
            opts = {
                "frames": frames,
                "origin": (
                    "launch_first_instruction" if first else "next_frame_boundary"
                ),
                "event_classes": [
                    "frame_boundary",
                    BLOCK,
                    LAUNCH_FENCE if first else FENCE,
                    "frame_completed",
                ],
                "output_root": str(out),
            }
            result, failed = w.call_result(
                "debug",
                {
                    "operation": "record_window",
                    "arguments": opts,
                    "known_capability_revision": w.call("status")[
                        "capability_revision"
                    ],
                },
            )

            if expect_refusal:
                assert failed and result["error"]["code"] == "recording_failed", result
                assert "no verifiable frame origin" in result["error"]["message"], (
                    result
                )
            else:
                assert not failed, result
            return result

        saved = {"path": str(out / "entry.state")}
        w.call("save_state", saved)
        ref = capture(True, args.fields)
        assert ref["integrity"] == "complete", ref
        cli = args.bin / ("emucap.exe" if os.name == "nt" else "emucap")
        proof = verify_trace(cli, ref)
        assert proof["f_start"] == 0 and proof["f_end"] == args.fields
        assert proof["producer_coverage"]["first_ordinal"] == 0
        adjacent = capture(False)
        next_proof = verify_trace(cli, adjacent)
        assert (
            next_proof["f_start"] == args.fields
            and next_proof["producer_coverage"]["first_ordinal"]
            == proof["producer_coverage"]["end_ordinal_exclusive"]
        )
        if args.fields > 1:
            assert proof["instruction_records"] > 0

        def events(reference):
            files = sorted((Path(reference["bundle_path"]) / "events").glob("*.ndjson"))
            for path in files:
                with path.open() as stream:
                    for line in stream:
                        yield json.loads(line)

        initial = events(ref)
        assert next(initial)["class"] == "frame_boundary"
        fence = next(initial)
        assert (
            fence["class"] == LAUNCH_FENCE
            and fence["payload"]["entry_pc"] == pc
            and fence["payload"]["initial_partial_field"]
        )
        stream = initial if proof["instruction_records"] else events(adjacent)
        first = next(event for event in stream if event["class"] == BLOCK)
        assert first["payload"]["ordinal"] == 0
        assert struct.unpack_from(
            "<II", bytes.fromhex(first["payload"]["block_hex"]), 24
        ) == (pc, file_word(content, pc))
        assert not w.call("status")["launch_start"]["controlled"]
        w.call("load_state", saved)
        assert w.call("get_state")["state"]["cpu.pc"] == pc
        assert not w.call("status")["launch_start"]["controlled"]
        rejected = capture(True, expect_refusal=True)
        dump(
            out / "result.json",
            {
                "entry": entry,
                "first": proof,
                "second": next_proof,
                "first_opcode": file_word(content, pc),
                "reused_origin": rejected,
            },
        )
    finally:
        if session and session.get("launched"):
            w.call("stop", {"launch_id": session["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", choices=["gamecube", "wii"], required=True)
    p.add_argument("--content", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--disc", action="store_true")
    p.add_argument("--fields", type=int, choices=[1, 2], default=1)
    check(p.parse_args())
