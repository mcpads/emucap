#!/usr/bin/env python3
"""Verify guest RTC reads through the cartridge, including a clock rewind on restore."""
import argparse
import json
import os
from pathlib import Path
import struct

from processor_clock import ROOT, Witness, cartridge, free_port
from observation_speed import core_binary


def clock_reader():
    # The ARM7 repeatedly reads the three BCD time bytes over the DS serial RTC
    # and publishes one complete sample in main RAM with a high-byte marker.
    code = [
        0xE3A00301, 0xE2800F4E,  # r0 = RTC port 0x04000138
        0xE3A03402, 0xE2833801,  # r3 = result 0x02010000
    ]
    start = len(code)

    def pins(value):
        code.extend([0xE3A01000 | value, 0xE1C010B0])  # MOV r1, value / STRH r1, [r0]

    pins(0x72)
    pins(0x76)
    for bit in range(7, -1, -1):  # 0x67 reads the time, command MSB first
        value = 0x74 | ((0x67 >> bit) & 1)
        pins(value | 2)
        pins(value)
    code.extend([0xE3A02000, 0xE3A04018])  # r2 = 0, r4 = 24 bits
    pins(0x66)
    pins(0x64)
    code.extend([
        0xE1D010B0, 0xE2011001,  # LDRH r1, [r0] / AND r1, r1, 1
        0xE1A020A2, 0xE1822B81,  # r2 = (r2 >> 1) | (r1 << 23)
        0xE2544001, 0x1AFFFFF5,  # SUBS r4, r4, 1 / BNE to the read clock edge
        0xE382245A, 0xE5832000,  # marker = 0x5a / STR r2, [r3]
    ])
    code.append(0xEA000000 | ((start - len(code) - 2) & 0xFFFFFF))
    return struct.pack(f"<{len(code)}I", *code)


def run(args, rom, name, fixed):
    out = args.output / name
    out.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / 'home'),
               EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_NDS_RTC="NRTC1" if not fixed else "HOST")
    if args.binary:
        env["EMUCAP_DESMUME_BIN"] = str(args.binary.resolve(strict=True))
    w = Witness(out, env, core_binary(args.bin, "emucap-mcp"))
    launch = None

    def sample(frames, expected):
        if frames:
            assert w.call("step", dict(unit="frames", count=frames))["status"] == "completed"
        read = w.call("read_memory", dict(memory_type="arm7", address=0x02010000, length=4))
        value = bytes.fromhex(read["hex"])
        assert value == bytes((0, 0, expected, 0x5A)), (value, expected)
        return value.hex()

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("nds", rom, execution_profile="nds_fixed_rtc" if fixed else None)
        status = w.call("status")
        assert status["runtime_instance"]["launch_id"] == launch["launch_id"]
        host = status["emulator_identity"]["host_build"]
        start = status["launch_start"]
        assert start["controlled"] and start["global_ordinal"] == 0
        # DeSmuME exposes the libnds argv header at direct entry. The path
        # must be independent of the host installation and staging directory.
        def read_guest(address, length):
            reply = w.call("read_memory", dict(memory_type="arm7", address=address, length=length))
            return bytes.fromhex(reply["hex"])

        magic, address, length = struct.unpack("<III", read_guest(0x027FFE70, 12))
        expected = b"fat:/rtc.nds\0"
        assert magic == 0x5F617267 and length == len(expected), (magic, length)
        assert read_guest(address, length) == expected
        result = {"firmware": host["firmware_manifest_sha256"], "binary": host["binary_sha256"]}
        if not fixed:
            assert "rtc" not in host["firmware_manifest"] and "execution_profile" not in start
            return result
        assert host["firmware_manifest"]["rtc"] == "NRTC1"
        assert start["execution_profile"] == "nds_fixed_rtc"
        assert start["conditions_sha256"] == launch["execution_profile"]["conditions_sha256"]
        state = dict(path=str(out / "second.state"))
        early = sample(10, 0)
        first = sample(80, 1)
        w.call("save_state", state)
        later = sample(60, 2)
        w.call("load_state", state)
        assert sample(0, 1) == first
        assert sample(1, 1) == first
        assert sample(59, 2) == later
        result.update(samples=[early, first, later], restored=True,
                      conditions_sha256=start["conditions_sha256"])
        return result
    finally:
        try:
            if launch:
                reply = w.call("stop", {"launch_id": launch["launch_id"]})
                assert reply["stopped"] and reply["processes"]["completed"]
        finally:
            w.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    rom = args.output / "rtc.nds"
    cartridge(rom, [struct.pack("<I", 0xEAFFFFFE), clock_reader()])
    first = run(args, rom, "fixed", True)
    other = run(args, rom, "fresh", True)
    ordinary = run(args, rom, "default", False)
    assert first == other
    assert first["binary"] == ordinary["binary"] and first["firmware"] != ordinary["firmware"]
    (args.output / "result.json").write_text(json.dumps(dict(fixed=first, ordinary=ordinary), indent=2))


if __name__ == "__main__":
    main()
