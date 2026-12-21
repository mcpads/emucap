#!/usr/bin/env python3
"""Compare Game Gear and Master System bank tags with ROM and RAM code actually executed."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def cartridge(path, codemasters):
    rom = bytearray(4 * 0x4000)
    # DI; LD SP,$DFE0. The beginning of the program also exists in bank 3 so
    # execution continues when the Codemasters mapper replaces all of slot 0.
    program = bytearray.fromhex("f3 31e0df")
    expected = []

    def write(address, value):
        program.extend(bytes([0x3e, value, 0x32]) + address.to_bytes(2, "little"))

    def call(address, bank, value):
        program.extend(b"\xcd" + address.to_bytes(2, "little"))
        program.extend(b"\x32" + (0xc010 + len(expected)).to_bytes(2, "little"))
        expected.append((address, bank, value))

    for bank, base, value in [(0, 0x100, 0x10), (3, 0x100, 0x31), (3, 0x500, 0x35), (2, 0x2000, 0x2a)]:
        offset = bank * 0x4000 + base
        rom[offset:offset + 3] = bytes([0x3e, value, 0xc9])  # LD A,n; RET
    call(0x100, 0, 0x10)
    write(0x0000 if codemasters else 0xfffd, 3)
    call(0x100, 3 if codemasters else 0, 0x31 if codemasters else 0x10)
    call(0x500, 3, 0x35)
    write(0x8000 if codemasters else 0xffff, 2)
    call(0xa000, 2, 0x2a)
    write(0x4000 if codemasters else 0xfffc, 0x81 if codemasters else 8)
    for i, byte in enumerate((0x3e, 0xab, 0xc9)):
        write(0xa000 + i, byte)
    call(0xa000, None, 0xab)
    program.extend(bytes.fromhex("18fe"))
    for base in (0, 3 * 0x4000):
        rom[base:base + len(program)] = program
    if codemasters:
        rom[0x7fe6:0x7fea] = bytes.fromhex("0100 ffff")
    path.write_bytes(rom)
    return expected


def verify(mode, mapper, out):
    out.mkdir(parents=True, exist_ok=False)
    rom = out / ("mapper." + mode)
    expected = cartridge(rom, mapper == "codemasters")
    image = rom.read_bytes()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / "home"))
    env.pop("MESEN_BIN", None)
    w = Witness(out, env)
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("gamegear", rom)
        try:
            status = w.call("status")
            assert status["bank_tagging"]
            def debug(op, **args):
                return w.call("debug", dict(operation=op, arguments=args, known_capability_revision=status["capability_revision"]))
            for kind in ("exec", "opcode_fetch", "operand_fetch"):
                w.call("set_breakpoint", dict(kind=kind, memory_type="smsMemory", start=0, end=0xbfff, pause_on_hit=False))
            debug("set_trace", enabled=True)
            # The thirteenth instruction calls $0500 from the remapped low window.
            w.call("step", dict(unit="instructions", count=13))
            stack = w.call("call_stack")["call_stack"]
            assert stack == [{"pc": 0x15, "bank": 3 if mapper == "codemasters" else 0}], stack
            w.call("step", dict(unit="instructions", count=35))
            trace = debug("get_trace", count=48)["trace"]
            debug("set_trace", enabled=False)
            batch = w.call("poll_events")
            assert batch.get("dropped", 0) == 0
            events = batch["events"]
            hits = [e for e in events if e.get("kind") == "exec"]
            assert len(hits) == len(trace) == 48
            assert [(e["pc"], e["value"], e.get("bank")) for e in hits] == [
                (e["pc"], e["op"], e.get("bank")) for e in trace]
            reads = [e for e in events if e.get("fetch") and e["fetch"]["address"] in (0x101, 0x501, 0xa001)]
            assert len(reads) == len(expected)
            for e, (pc, bank, value) in zip(reads, expected):
                f = e["fetch"]
                m = f["mapping"]
                assert e["pc"] == pc and f["value"] == value and e["kind"] == "operand_fetch"
                assert e.get("bank") == bank
                if bank is None:
                    assert m["memory_type"] == "smsCartRam"
                else:
                    offset = bank * 0x4000 + (pc + 1) % 0x4000
                    assert m["memory_type"] == "smsPrgRom" and m["offset"] == offset and image[offset] == value
            values = bytes.fromhex(w.call("read_memory", dict(memory_type="smsMemory", address=0xc010, length=len(expected)))["hex"])
            assert list(values) == [row[2] for row in expected]
            info = w.call("get_rom_info")
            assert info["sha1"].lower() == hashlib.sha1(image).hexdigest()
            (out / "result.json").write_text(json.dumps(dict(system=mode, mapper=mapper, server_build=status["server_build"],
                launch=launch["launch_id"], image_sha256=hashlib.sha256(image).hexdigest(), host_build=status["host_build"],
                trace_records=len(trace), call_stack=stack, guest_bytes=list(values), reads=reads), indent=2) + "\n")
        finally:
            w.call("stop", dict(launch_id=launch["launch_id"]))
    finally:
        w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=("gg", "sms"), required=True)
    parser.add_argument("--mapper", choices=("sega", "codemasters"), required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    verify(args.system, args.mapper, args.output.resolve())
