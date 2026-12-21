#!/usr/bin/env python3
"""Check the split $008024 instruction in the Japanese SNES Madou cartridge."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile

from support import McpProcess, ROOT


ROM_SHA = "72e7ff7857f577809b585f67f9c6b2211e6648c4f86519fc6c66e3f4bfd49f59"
CLASSES = ["frame_boundary", "snes_instruction_counter_fence", "snes_cpu_dispatch",
           "snes_content_read", "frame_completed"]


def capture(args, work):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(args.repo.resolve()),
               EMUCAP_EMU_HOME=str(work / "home"), EMUCAP_PORT=str(port))
    mcp = McpProcess(args.mcp.resolve(), env)
    runs = []
    try:
        mcp.initialize()
        mcp.tool("bootstrap", {})
        for fields in (3, 2):
            launch = mcp.tool("launch", dict(system="snes", execution_profile="repeatable",
                              content_path=str(args.rom.resolve()), start_frozen=True,
                              display=False, sound=False))
            runs.append([])
            try:
                revision = mcp.tool("status", {})["capability_revision"]
                for i in range(fields):
                    request = dict(origin="next_frame_boundary" if i else "reset_release",
                                   frames=1, output_root=str(work), event_classes=CLASSES)
                    ref = mcp.tool("debug", dict(operation="record_window",
                                   known_capability_revision=revision, arguments=request))
                    assert ref["integrity"] == "complete" and not ref["dropped"], ref
                    runs[-1].append([ref["bundle_path"], ref["manifest_sha256"]])
            finally:
                mcp.tool("stop", {"launch_id": launch["launch_id"]})
    finally:
        mcp.close()
    return runs


def boundary(ref, primary):
    directory = Path(ref[0])
    manifest = json.loads((directory / "manifest.json").read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    reads = []
    fences = []
    dispatches = 0
    tail = None
    with (directory / member["path"]).open("rb") as stream:
        for line in stream:
            event = json.loads(line)
            p = event["payload"]
            if event["class"] == "snes_instruction_counter_fence":
                fences.append((p["closing"], p["epoch"], p["native_count"], event["clock"]["tick"]))
            elif event["class"] == "snes_cpu_dispatch":
                if not primary:
                    break
                dispatches += 1
                tail = p
                reads.clear()
            elif event["class"] == "snes_content_read" and p["operation"] in (2, 3):
                reads.append([p[k] for k in ("operation", "bus_address", "content_offset", "value")])
    return dispatches, tail, reads, fences


def verify(args, runs):
    first, adjacent, skipped = runs[0]
    independent = runs[1][1]
    count, tail, prefix, (opened, closed) = boundary(first, True)
    _, _, suffix, (reopened,) = boundary(adjacent, False)
    assert tail["ordinal"] == 6676 and tail["pc"] == 0x8024, tail
    assert (opened[0], closed[0], reopened[0]) == (False, True, False)
    assert closed[1:] == reopened[1:] and closed[2] - opened[2] == count == 6677
    assert len(prefix) == 2 and len(suffix) == 1
    assert [r[0] for r in prefix + suffix] == [2, 3, 3]
    assert [r[1] for r in prefix + suffix] == list(range(0x8024, 0x8027))
    assert boundary(independent, False)[2] == suffix

    command = [args.cli, "verify-snes-prg-decode", first[0], "--manifest-sha256", first[1],
               "--rom", args.rom, "--ordinal", str(tail["ordinal"])]
    def invoke(ref=None, error=None):
        cmd = command + (["--finish-with", ref[0], "--finish-manifest-sha256", ref[1]] if ref else [])
        p = subprocess.run(cmd, capture_output=True, text=True)
        if error:
            assert p.returncode and error in p.stderr, (cmd, p.stderr)
            return error
        assert not p.returncode, p.stderr
        return json.loads(p.stdout)

    rejected = {"primary_alone": invoke(error="incomplete serviced PRG encoding at dispatch 6676")}
    result = invoke(adjacent)
    assert result["instruction_records"] == count
    witness = result["continuation"]
    assert witness["manifest_sha256"] == adjacent[1] and witness["leading_instruction_reads"] == len(suffix)
    assert (witness["first_native_ordinal"], witness["seam_tick"]) == closed[2:]
    selected = result["selected"]
    assert selected["pc"] == tail["pc"] and selected["ordinal"] == tail["ordinal"]
    assert selected["file_offsets"] == [r[2] for r in prefix + suffix]
    image = args.rom.read_bytes()
    assert selected["bytes"] == [r[3] for r in prefix + suffix] == [image[o] for o in selected["file_offsets"]]
    for label, ref in [("independent_launch", independent), ("nonadjacent", skipped)]:
        rejected[label] = invoke(ref, "continuation does not share the native SNES field seam")
    return dict(receipt=result, primary_reads=prefix, continuation_reads=suffix, rejected=rejected)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--rom", required=True, type=Path)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    args = p.parse_args()
    assert hashlib.sha256(args.rom.read_bytes()).hexdigest() == ROM_SHA, "unexpected stock ROM hash"
    with tempfile.TemporaryDirectory(prefix="snes-decode-seam-") as directory:
        print(json.dumps(verify(args, capture(args, Path(directory))), indent=2))


if __name__ == "__main__":
    main()
