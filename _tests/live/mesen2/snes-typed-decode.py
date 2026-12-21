#!/usr/bin/env python3
"""Verify complete serviced W65C816 encodings against the pinned Retro Typed ISA."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import tempfile

from support import McpProcess, ROOT


def cartridge(path, prefix, ram):
    make = runpy.run_path(str(Path(__file__).with_name("snes-instruction-trace.py")))["cartridge"]
    make(path, stopped=True)
    image = bytearray(path.read_bytes())
    if ram:
        # Write STP into WRAM and jump there. Its opcode has no PRG read.
        program = "a9 db 8f 00 10 7e 5c 00 10 7e"
    else:
        # Invoke the same LDA/LDX immediates with different E/M/X states. The
        # following EA is either the operand's high byte or a real NOP dispatch.
        program = ("20 40 80 18 fb c2 30 20 40 80 20 50 80 e2 20 "
                   "20 40 80 20 50 80 c2 20 e2 10 20 40 80 20 50 80 5c 30 80 80")
        image[0x40:0x44] = bytes.fromhex("a9 81 ea 60")
        image[0x50:0x54] = bytes.fromhex("a2 07 ea 60")
        # Two PRG data reads from an address also executed by this program.
        image[0x30:0x35] = bytes.fromhex("af 40 80 80 db")
    code = bytes.fromhex(program)
    image[:len(code)] = code
    image[0x7fdc:0x7fe0] = bytes.fromhex("ff ff 00 00")
    checksum = sum(image) & 0xffff
    image[0x7fdc:0x7fe0] = (checksum ^ 0xffff).to_bytes(2, "little") + checksum.to_bytes(2, "little")
    path.write_bytes(bytes([0xa5]) * prefix + image)


def capture(mcp, media, output):
    launch = mcp.tool("launch", dict(system="snes", content_path=str(media), execution_profile="repeatable",
                                      start_frozen=True, display=False, sound=False))
    try:
        ref = mcp.tool("debug", dict(operation="record_window",
                       known_capability_revision=mcp.tool("status", {})["capability_revision"],
                       arguments=dict(origin="reset_release", frames=1, output_root=str(output), event_classes=[
                           "frame_boundary", "snes_instruction_counter_fence", "snes_cpu_dispatch",
                           "snes_content_read", "frame_completed"])))
        assert ref["integrity"] == "complete" and not ref["dropped"]
        return Path(ref["bundle_path"]), ref["manifest_sha256"]
    finally:
        mcp.tool("stop", {"launch_id": launch["launch_id"]})


def check(command, reason=None):
    result = subprocess.run(command, text=True, capture_output=True)
    if reason:
        assert result.returncode and reason in result.stderr, (result.returncode, result.stderr)
        return
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def forge(bundle, directory, change):
    dest = directory / change / bundle.name
    shutil.copytree(bundle, dest)
    path = dest / "manifest.json"
    manifest = json.loads(path.read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    stream = dest / member["path"]
    events = [json.loads(line) for line in stream.read_bytes().splitlines()]
    row = next(i for i, e in enumerate(events) if e["class"] == "snes_cpu_dispatch" and e["payload"]["ordinal"] == 8)
    if change == "width":
        events[row]["payload"]["ps"] |= 0x20
    elif change == "bank":
        events[row]["payload"]["k"] = 1
    elif change == "operand":
        events[row + 3]["payload"]["operation"] = 0
    else:
        events[row + 2]["payload"]["bus_address"] += 1
    data = b"".join(json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events)
    stream.write_bytes(data)
    manifest["counters"]["bytes"] = member["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    path.write_bytes(raw)
    return dest, hashlib.sha256(raw).hexdigest()


def run(args, directory):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(directory / "home"),
               EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(), env)
    results = []
    cli = args.cli.resolve()
    try:
        mcp.initialize()
        mcp.tool("bootstrap", {})
        for name, prefix, ram in [("native", 0, False), ("header", 512, False), ("ram", 0, True)]:
            out = directory / name
            out.mkdir()
            media = out / ("width.smc" if prefix else "width.sfc")
            cartridge(media, prefix, ram)
            bundle, sha = capture(mcp, media, out)
            def command(path=bundle, digest=sha):
                return [cli, "verify-snes-prg-decode", path, "--manifest-sha256", digest, "--rom", media,
                        *(["--copier-header"] if prefix else [])]
            if ram:
                check(command(), "incomplete serviced PRG encoding")
                continue
            receipt = check(command())
            assert receipt["verified_prg_reads"] == receipt["executed_prg_bytes"] + 2
            for ordinal, offset, length, fallthrough in [(1, 0x40, 2, 0x8042), (8, 0x40, 3, 0x8043),
                                                        (11, 0x50, 3, 0x8053), (15, 0x40, 2, 0x8042),
                                                        (19, 0x50, 3, 0x8053), (24, 0x40, 3, 0x8043),
                                                        (27, 0x50, 2, 0x8052)]:
                row = check([*command(), "--ordinal", str(ordinal)])["selected"]
                assert row["pc"] == 0x8000 + offset and row["emulation"] == (ordinal == 1)
                assert row["bytes"] == list(media.read_bytes()[prefix+offset:prefix+offset+length])
                assert row["file_offsets"] == list(range(prefix+offset, prefix+offset+length))
                assert row["static_control"]["fallthrough_pc"] == fallthrough
            first = check([*command(), "--ordinal", "0"])["selected"]["static_control"]
            assert (first["action"], first["direct_target_pc"], first["return_site_pc"]) == ("linked_transfer", 0x8040, 0x8003)
            last = check([*command(), "--ordinal", str(receipt["instruction_records"]-1)])["selected"]
            assert last["pc"] == 0x808034 and last["static_control"]["action"] == "boundary"
            check([*command(), "--ordinal", str(receipt["instruction_records"])], "outside the decoded interval")
            if not prefix:
                for change, reason in [("width", "typed encoding differs"), ("bank", "program bank differs"),
                                       ("operand", "incomplete serviced PRG encoding"), ("address", "PRG instruction read differs")]:
                    check(command(*forge(bundle, out, change)), reason)
            results.append(receipt)
    finally:
        mcp.close()
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="snes-typed-decode-") as directory:
        result = run(args, Path(directory))
    args.output.write_text(json.dumps(result, indent=2) + "\n")
