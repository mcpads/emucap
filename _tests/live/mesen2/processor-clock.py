#!/usr/bin/env python3
"""Verify clock epochs and pre-execution mapper coordinates through managed MCP."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket

from support import ROOT, McpProcess, default_binary
import gb_mapper_fixture

SYSTEMS = {
    ".nes": ("nes", "nesMemory", "nes.rp2a03_cycle"),
    ".gb": ("gb", "gameboyMemory", "gb.sm83_cycle"),
    ".gbc": ("gbc", "gameboyMemory", "gb.sm83_cycle"),
    ".gba": ("gba", "gbaMemory", "gba.arm7_cycle"),
    ".sms": ("gamegear", "smsMemory", "sms.z80_cycle"),
    ".gg": ("gamegear", "smsMemory", "sms.z80_cycle"),
    ".sfc": ("snes", "snesMemory", "snes.65816_cycle"),
}


def measure(rom, output, binary, mcp_binary, mapper_witness, fetch_witness, mixed_arm, gb_mapper=None):
    system, bus, domain = SYSTEMS[rom.suffix]
    output.mkdir(parents=True, exist_ok=False)
    if gb_mapper:
        if system not in {"gb", "gbc"}:
            raise ValueError("a GB mapper needs a .gb or .gbc header source")
        fixture = output / (gb_mapper + rom.suffix)
        gb_mapper_fixture.build(rom, fixture, gb_mapper)
        rom = fixture
        fetch_witness = True
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_EMU_HOME=str(output / "home"),
               EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=os.getenv("EMUCAP_REPO_ROOT", str(ROOT)), EMUCAP_SESSION_ID="clock-" + rom.suffix[1:])
    if binary:
        env["MESEN_BIN"] = str(binary)
    else:
        env.pop("MESEN_BIN", None)
        binary = default_binary().resolve()
    mcp = McpProcess(mcp_binary, env, output / "mcp.log")
    launch_id = None
    def call(method, **params):
        result = mcp.tool(method, params)
        with (output / "calls.jsonl").open("a") as log:
            print(json.dumps(dict(method=method, params=params, result=result)), file=log)
        return result

    try:
        mcp.initialize()
        call("bootstrap")
        launch = call("launch", content_path=str(rom), system=system, name="clock-witness",
                      start_frozen=True, display=False, sound=False)
        launch_id = launch["launch_id"]
        assert Path(launch["binary"]).resolve() == binary
        if mixed_arm or (fetch_witness and system in {"gb", "gbc"}):
            entry = 0x080000c0 if mixed_arm else 0x0150
            call("set_breakpoint", kind="exec", memory_type=bus, start=entry, end=entry, pause_on_hit=True)
            call("step", unit="frames", count=500)
            assert any(e.get("pc") == entry for e in call("poll_events")["events"])
            call("clear_all_breakpoints")
        call("step", unit="instructions", count=1)
        status = call("status")
        assert status["halt_savestate_safe"]
        assert status["execution_mapping_capability"]["offset_origin"] == "native_memory_view"
        if domain:
            assert status["processor_clock_capability"]["domain"] == domain
            before = status["processor_observation"]
            assert before["boundary"] == "instruction_halt" and before["runtime_generation"] == launch_id
            assert before == call("get_state", groups=["cpu"])["processor_observation"]
            epoch = before["clock_epoch"]
            state = str(output / "origin.mss")
            call("save_state", path=state, **({"snapshot_key": "clock-origin"} if system == "snes" else {}))
        size = next(r["size"] for r in status["memory_regions"] if r["memory_type"] == bus)
        call("set_breakpoint", kind="exec", memory_type=bus, start=0, end=size-1, pause_on_hit=False)
        if fetch_witness:
            kinds = {k["kind"] for k in status["breakpoint_kinds"]}
            assert "opcode_fetch" in kinds
            call("set_breakpoint", kind="opcode_fetch", memory_type=bus, start=0, end=size-1, pause_on_hit=False)
            if system != "gba" and not mapper_witness:
                assert "operand_fetch" in kinds
                call("set_breakpoint", kind="operand_fetch", memory_type=bus, start=0, end=size-1, pause_on_hit=False)
        count = (48 if fetch_witness else 96) if mapper_witness else 8
        if gb_mapper:
            steps = gb_mapper_fixture.BANK_CASES[gb_mapper][2]
            for address in sorted({addr for addr, _, _, _ in steps}):
                call("set_breakpoint", kind="write", memory_type=bus, start=address, end=address, pause_on_hit=False)
            count = 32
            def debug(operation, **arguments):
                return call("debug", operation=operation, arguments=arguments,
                            known_capability_revision=status["capability_revision"])
            debug("set_trace", enabled=True)
            call("step", unit="instructions", count=20)
            stack = call("call_stack")["call_stack"]
            assert stack[-1] == {"pc": 0x171, "bank": steps[-1][2]}, stack
            call("step", unit="instructions", count=count-20)
            trace = debug("get_trace", count=count)["trace"]
            debug("set_trace", enabled=False)
        else:
            call("step", unit="instructions", count=count)
        batch = call("poll_events")
        hits = [e for e in batch["events"] if e.get("type") == "breakpoint_hit" and e.get("kind") == "exec"]
        fetches = [e for e in batch["events"] if e.get("fetch")]
        if fetch_witness:
            assert fetches
            image = rom.read_bytes()
            for event in fetches:
                f = event["fetch"]
                assert f["address"] == event["address"] == f["mapping"]["bus_address"]
                assert f["value"] == event["value"] and f["mapping"]["status"] == "mapped"
                assert f["mapping_boundary"] == "debug_translation_after_read"
                assert event["processor_observation"]["boundary"] == "fetch_read"
                assert f["width_bytes"] in ((2, 4) if system == "gba" else (1,))
                view = f["mapping"]["memory_type"]
                offset = f["mapping"]["offset"]
                if view.endswith("PrgRom"):
                    if rom.suffix == ".nes": offset += 16 + (512 if image[6] & 4 else 0)
                    width = f["width_bytes"]
                    assert f["value"] == int.from_bytes(image[offset:offset+width], "little"), (f, offset)
                elif view == "gbaBootRom":
                    firmware = Path(env["EMUCAP_GBA_BIOS"]).read_bytes()
                    assert f["value"] == int.from_bytes(firmware[offset:offset+f["width_bytes"]], "little")
            if system != "gba":
                observed_fetch = {(e["fetch"]["address"], e["fetch"]["value"], e["fetch"]["mapping"]["offset"])
                                  for e in fetches if e["kind"] == "opcode_fetch"}
                assert all((e["pc"], e["value"], e["execution_mapping"]["offset"]) in observed_fetch for e in hits)
            else:
                assert all(e["fetch"]["kind"] == "pipeline_prefetch" for e in fetches)
                if mixed_arm:
                    assert {e["fetch"]["width_bytes"] for e in fetches} == {2, 4}
                    dispatched = {e["pc"] for e in hits}
                    assert 0x080000e0 in dispatched and 0x080000e2 not in dispatched
                    assert any(e["address"] == 0x080000e2 for e in fetches)

        assert len(hits) == count and not batch.get("dropped", 0), batch
        clocks = []
        ordinals = []
        for hit in hits:
            pc = hit["pc"]
            assert pc == hit["regs"]["pc"] == hit["address"]
            mapped = hit["execution_mapping"]
            assert mapped["bus_address"] == pc and mapped["bus_memory_type"] == bus
            assert mapped["status"] == "mapped", mapped
            assert isinstance(mapped["offset"], int) and mapped["offset"] >= 0
            if domain:
                obs = hit["processor_observation"]
                assert obs["boundary"] == "cpu_callback" and obs["pc"] == pc
                assert obs["cpu"] == hit["cpu"] and obs["clock_epoch"] == epoch
                assert obs["runtime_generation"] == launch_id and obs["clock"]["domain"] == domain
                assert obs["clock"]["valid"] and isinstance(obs["clock"]["value"], int)
                assert isinstance(obs["master_clock"], int)
                if system != "snes": assert obs["master_clock"] == obs["clock"]["value"]
                assert obs["debugger_generation"] == before["debugger_generation"]
                ordinals.append(obs["instruction_ordinal"])
                clocks.append(obs["clock"]["value"])
        if mapper_witness:
            image = rom.read_bytes()
            observed = {(e["pc"], e["execution_mapping"]["memory_type"], e["execution_mapping"]["offset"], e["value"])
                        for e in hits if e["pc"] in {0x8000, 0x0200}}
            assert observed == {
                (0x8000, "nesPrgRom", 0, image[16]),
                (0x8000, "nesPrgRom", 16384, image[16+16384]),
                (0x0200, "nesInternalRam", 0x0200, image[16]),
                (0x0200, "nesInternalRam", 0x0200, image[16+16384]),
            }, observed
        if domain:
            assert all(b == a + 1 for a,b in zip(ordinals, ordinals[1:])), ordinals
            assert all(a < b for a,b in zip(clocks, clocks[1:])), clocks
            after = call("get_state", groups=["cpu"])["processor_observation"]
            assert before["clock"]["value"] <= clocks[0] and clocks[-1] <= after["clock"]["value"]
            call("clear_all_breakpoints")
            call("load_state", path=state)
            restored = call("get_state", groups=["cpu"])["processor_observation"]
            assert restored["runtime_generation"] == launch_id and restored["clock_epoch"] > epoch
            assert (restored["pc"], restored["clock"]) == (before["pc"], before["clock"])
        if fetch_witness and mapper_witness:
            cap = status["processor_clock_capability"]["event_capacity"]
            call("set_breakpoint", kind="opcode_fetch", memory_type=bus, start=0, end=size-1, pause_on_hit=False)
            call("step", unit="instructions", count=cap+4)
            overflow = call("poll_events")
            assert len(overflow["events"]) == cap and overflow["dropped"] == 4, overflow["dropped"]
            call("clear_all_breakpoints")
        build = json.loads((binary.parent / "emucap-mesen-build.json").read_text())
        managed = binary.parent / "Mesen.dll"
        result = {"host_build": build,
                "managed_sha256": hashlib.sha256(managed.read_bytes()).hexdigest() if managed.is_file() else None,
                "system": system, "mode": rom.suffix[1:], "domain": domain, "clocks": clocks,
                "rom_sha256": hashlib.sha256(rom.read_bytes()).hexdigest(),
                "fetches": len(fetches), "fetch_widths": sorted({f["fetch"]["width_bytes"] for f in fetches}),
                "mapping": [e["execution_mapping"] for e in hits]}
        if gb_mapper:
            info = call("get_rom_info")
            result[gb_mapper] = gb_mapper_fixture.verify(batch["events"], launch_id, epoch, image, gb_mapper)
            assert [(e["pc"], e["op"], e["bank"]) for e in trace] == [
                (e["pc"], e["value"], e["bank"]) for e in hits]
            capacities = {r["memory_type"]: r["size"] for r in status["memory_regions"]
                          if r["memory_type"] in ("gbWorkRam", "gbVideoRam")}
            expected_sizes = (0x8000, 0x4000) if system == "gbc" else (0x2000, 0x2000)
            assert (capacities["gbWorkRam"], capacities["gbVideoRam"]) == expected_sizes
            result[gb_mapper]["memory_sizes"] = capacities
            result[gb_mapper]["trace_records"] = len(trace)
            result[gb_mapper]["mode1_call_site" if gb_mapper in ("mbc1", "mbc1m") else "call_site"] = stack[-1]
            result[gb_mapper]["launch_id"] = launch_id
            result[gb_mapper]["clock_epoch"] = epoch
            assert Path(info["path"]).resolve(strict=True) == rom
            assert info["sha1"].lower() == hashlib.sha1(rom.read_bytes()).hexdigest()
            result[gb_mapper]["native_rom_sha1"] = info["sha1"].lower()
        return result
    finally:
        try:
            if launch_id: call("stop", launch_id=launch_id)
        finally:
            mcp.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path, help="override the managed launcher default Mesen host")
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    parser.add_argument("--mixed-arm", action="store_true", help="verify ARM/Thumb mixed-mode fetch fixture")
    parser.add_argument("--fetch-witness", action="store_true", help="require native opcode/operand read callbacks")
    parser.add_argument("--mapper-witness", action="store_true",
                        help="verify the NES mapper-2 fixture and its self-modifying RAM code")
    mapper = parser.add_mutually_exclusive_group()
    mapper.add_argument("--gb-mapper", choices=sorted(gb_mapper_fixture.BANK_CASES))
    mapper.add_argument("--mbc1-witness", dest="gb_mapper", action="store_const", const="mbc1",
                        help="generate and verify MBC1 ROM0/ROMX fixtures using the supplied cartridge headers")
    parser.add_argument("rom", type=Path, nargs="+")
    args = parser.parse_args()
    for path in args.rom:
        out = args.output.resolve() / path.suffix[1:]
        result = measure(path.resolve(), out, args.binary.resolve() if args.binary else None, args.mcp.resolve(), args.mapper_witness, args.fetch_witness, args.mixed_arm, args.gb_mapper)
        (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(result, flush=True)
