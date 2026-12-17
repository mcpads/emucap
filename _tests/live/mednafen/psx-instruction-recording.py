#!/usr/bin/env python3
"""Qualify native R3000A dispatch across adjacent managed recording windows."""
import argparse
import json
from pathlib import Path
import socket
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live/mesen2"))
from support import McpProcess
from dispatch_window import dispatch_window
from host_identity import host_environment, verify_bundle_host, verify_launch


def fixture(out):
    # Original reset ROM. DIVU / MFLO stalls the integer core on its modeled
    # divider, keeping a real full frame within the published stream bound.
    program = [0x2401000D, 0x24020007, 0x0022001B, 0x00001812, 0x1000FFFD, 0x24210001]
    bios = bytearray(512 * 1024)
    struct.pack_into("<6I", bios, 0, *program)
    firmware = out / "firmware"
    firmware.mkdir()
    for region in ("5500", "5501", "5502"):
        (firmware / f"scph{region}.bin").write_bytes(bios)
    executable = out / "fixture.exe"
    content = bytearray(4096)
    content[:8] = b"PS-X EXE"
    struct.pack_into("<4I", content, 0x10, 0x80010000, 0, 0x80010000, 2048)
    executable.write_bytes(content)
    return executable, firmware, program


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, help="explicit native build (defaults to the managed installation)")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = p.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    (out / "bundles").mkdir()
    executable, firmware, program = fixture(out)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    env = host_environment(
        args.binary,
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(port),
        EMUCAP_MEDNAFEN_FIRMWARE=str(firmware),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    mcp = McpProcess(args.mcp.resolve(), env, out / "mcp.log")

    def call(name, params):
        result = mcp.tool(name, params)
        with (out / "requests.jsonl").open("a") as log:
            log.write(
                json.dumps(dict(name=name, params=params, response=result)) + "\n"
            )
        return result

    def record(status, origin, launch):
        receipt, fences, digest, first_ops = dispatch_window(
            call, args.cli, out / "bundles", status, origin, "psx", 9)
        verify_bundle_host(out / "bundles" / receipt["capture_id"], launch)
        assert receipt["instruction_records"] > 1000
        if origin == "reset_release":
            assert [e["payload"]["pc"] for e in first_ops[:6]] == [
                0xBFC00000 + i * 4 for i in range(6)
            ]
            assert [e["payload"]["opcode"] for e in first_ops[:6]] == program
            assert (
                first_ops[2]["payload"]["gpr1"] == 13
                and first_ops[2]["payload"]["gpr2"] == 7
            )
            assert (
                first_ops[4]["payload"]["lo"] == 1
                and first_ops[4]["payload"]["hi"] == 6
            )
            assert first_ops[5]["payload"]["branch_delay"] != 0
            assert (
                first_ops[6]["payload"]["pc"] == 0xBFC00008
                and first_ops[6]["payload"]["gpr1"] == 14
            )
        return receipt, fences, digest

    try:
        mcp.initialize()
        call("bootstrap", {})
        runs = []
        reference = None
        for attempt in range(2):
            launch = call("launch", dict(system="psx", content_path=str(executable),
                          name="psx-dispatch-test", start_frozen=True, sound=False, display=False))
            try:
                verify_launch(launch, args.binary)
                status = call("status", {})
                first, opening, fingerprint = record(status, "reset_release", launch)
                if reference is None:
                    reference = fingerprint
                assert reference == fingerprint
                runs.append(dict(launch=attempt, receipt=first, fences=opening, fingerprint=fingerprint))
                if attempt == 0:
                    next_frame, following, continued_hash = record(status, "next_frame_boundary", launch)
                    assert opening[1]["clock"] == following[0]["clock"]
                    assert opening[1]["payload"]["epoch"] == following[0]["payload"]["epoch"]
                    assert opening[1]["payload"]["ordinal"] == following[0]["payload"]["ordinal"]
                    runs.append(dict(launch=attempt, receipt=next_frame, fences=following, fingerprint=continued_hash))
                    reset, fences, reset_hash = record(status, "reset_release", launch)
                    assert fences[0]["payload"]["epoch"] > following[1]["payload"]["epoch"]
                    assert fences[0]["payload"]["ordinal"] == 0 and reset_hash == reference
                    runs.append(dict(launch=attempt, receipt=reset, fences=fences, fingerprint=reset_hash))
            finally:
                call("stop", {"launch_id": launch["launch_id"]})
        (out / "result.json").write_text(json.dumps(dict(runs=runs), indent=2) + "\n")
    finally:
        mcp.close()


if __name__ == "__main__":
    main()
