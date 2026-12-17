#!/usr/bin/env python3
"""Supply a Mega Drive battery file, let the guest change it, have the host write it, and start from it."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import socket
import struct

from host_identity import host_environment, verify_launch

SUPPORT = runpy.run_path(str(Path(__file__).with_name("md-processor-clock.py")))
McpProcess, ROOT = SUPPORT["McpProcess"], SUPPORT["ROOT"]
SIZE = 0x4000


def cartridge(path):
    """Write a ROM with 16 KiB of battery RAM that increments its second byte once and then loops."""
    SUPPORT["fixture"](path)
    image = bytearray(path.read_bytes())
    image[0x1B0:0x1BC] = struct.pack(">III", 0x5241F820, 0x200001, 0x203FFF)
    # ADDQ.B #1,$200001; BRA.S to itself.
    image[0x200:0x20C] = bytes.fromhex("5239 0020 0001 60fe 4e71 4e71")
    checksum = sum(w for (w,) in struct.iter_unpack(">H", image[0x200:])) & 0xFFFF
    struct.pack_into(">H", image, 0x18E, checksum)
    path.write_bytes(image)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(mcp, rom, name, battery, binary):
    """Launch, advance one frame and return the changed battery byte with the launch and written-file facts."""
    arguments = dict(system="md", content_path=str(rom), name=name, execution_profile="repeatable",
                     start_frozen=True, display=False, sound=False)
    if battery is not None:
        arguments["battery_path"] = str(battery)
    launch = mcp.tool("launch", arguments)
    try:
        verify_launch(launch, binary)
        status = mcp.tool("status", {})
        mcp.tool("step", dict(unit="frames", count=1))
        byte = mcp.tool("read_memory", dict(memory_type="cpu", address=0x200001, length=1))
        written = mcp.tool("debug", dict(operation="save_battery",
                                         known_capability_revision=status["capability_revision"], arguments={}))
        after = mcp.tool("status", {})
        assert after["state"] == "frozen" and after["frame"] == status["frame"] + 1, (status, after)
        return launch, status, byte, written
    finally:
        mcp.tool("stop", {"launch_id": launch["launch_id"]})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="Pin a native binary (default: use managed discovery)")
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rom, plain, supplied, carried = root / "battery.md", root / "plain.md", root / "supplied.sav", root / "carried.sav"
    cartridge(rom)
    SUPPORT["fixture"](plain)
    initial = bytes([0x10, 0x41]) + bytes(range(2, 256)) + bytes(SIZE - 256)
    supplied.write_bytes(initial)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = host_environment(args.binary, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(root / "home"),
                           EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(strict=True), env, root / "mcp.log")
    try:
        mcp.initialize()
        plan = mcp.tool("launch_plan", dict(system="md", content_path=str(rom)))
        assert plan["battery_contract"]["supported"] is True, plan.get("battery_contract")

        launch, status, byte, written = run(mcp, rom, "battery-supplied", supplied, args.binary)
        expected = initial[:1] + b"\x42" + initial[2:]
        assert launch["battery_input"] == dict(bytes=SIZE, sha256=digest(initial)), launch.get("battery_input")
        assert status["runtime_instance"]["battery_input"] == launch["battery_input"], status["runtime_instance"]
        assert byte["hex"] == "42", byte
        assert written["bytes"] == SIZE and written["sha256"] == digest(expected), written
        assert Path(written["path"]).read_bytes() == expected
        carried.write_bytes(expected)

        launch, _, byte, written = run(mcp, rom, "battery-carried", carried, args.binary)
        assert launch["battery_input"]["sha256"] == digest(expected)
        assert byte["hex"] == "43" and written["sha256"] == digest(initial[:1] + b"\x43" + initial[2:]), written

        launch, status, byte, written = run(mcp, rom, "battery-absent", None, args.binary)
        assert launch.get("battery_input") is None and status["runtime_instance"].get("battery_input") is None
        blank = bytearray(b"\xff" * SIZE)
        blank[1] = 0
        assert byte["hex"] == "00" and Path(written["path"]).read_bytes() == blank, written

        for name, data in (("short", initial[:-1]), ("long", initial + b"\x00")):
            other = root / f"{name}.sav"
            other.write_bytes(data)
            refused = mcp.request("tools/call", dict(name="launch", arguments=dict(
                system="md", content_path=str(rom), name=f"battery-{name}", battery_path=str(other),
                start_frozen=True, display=False, sound=False)), timeout=90)["result"]
            facts = refused["structuredContent"]
            expected_line = f"Battery file is {len(data)} bytes; the cartridge save memory is {SIZE} bytes."
            assert refused.get("isError") and facts["launched"] is False, refused
            assert any(expected_line in line for line in facts["log_tail"]), facts.get("log_tail")

        launch = mcp.tool("launch", dict(system="md", content_path=str(plain), name="no-battery",
                                         start_frozen=True, display=False, sound=False))
        try:
            status = mcp.tool("status", {})
            assert "save_battery" not in status["methods"], "a cartridge without save memory advertised save_battery"
        finally:
            mcp.tool("stop", {"launch_id": launch["launch_id"]})
    finally:
        mcp.close()
    print(json.dumps(dict(passed=True, supplied=digest(initial), written=digest(expected))))


if __name__ == "__main__":
    main()
