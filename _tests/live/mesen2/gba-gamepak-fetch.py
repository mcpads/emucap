#!/usr/bin/env python3
"""Compare ARM7 execute-stage opcodes with Game Pak aliases and overwritten guest RAM."""

import argparse
import importlib
import json
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

guest = importlib.import_module("gba-irq-boundaries")
BASE = guest.BASE
RAM = guest.RAM + 0x100


def fixture(directory):
    bios, rom, _ = guest.firmware_and_rom(directory, False)
    data = bytearray(1 << 20)
    data[0xAC:0xB0] = b"FEMU"
    program = []
    literals = []

    def load(reg, value):
        literals.append((len(program), reg, value))
        program.append(0)

    def call(address):
        load(7, address)
        program.extend([0xE1A0E00F, 0xE12FFF17])  # MOV lr,pc; BX r7

    for address in (
        BASE + 0x300,
        0x0A000300,
        0x0C000300,
        BASE + 0x300300,
        BASE + 0x321,
    ):
        call(address)
    load(1, RAM)
    load(2, 0xE12FFF1E)  # BX lr
    program.append(0xE5812004)
    for value in (7, 9):
        load(2, 0xE3A00000 + value)  # MOV r0,#value
        program.append(0xE5812000)  # STR r2,[r1]
        call(RAM)
        program.append(0xE5810008 if value == 7 else 0xE581000C)
    load(4, 0x04000301)
    program.append(0xE3A06000)
    call(0x40)  # Enter the BIOS HALTCNT stub.
    program.append(0xEAFFFFFE)
    for idx, reg, value in literals:
        disp = (len(program) - idx - 2) * 4
        assert 0 <= disp < 0x1000
        program[idx] = 0xE59F0000 | reg << 12 | disp
        program.append(value)
    struct.pack_into("<I", data, 0, 0xEA00003E)
    struct.pack_into(f"<{len(program)}I", data, 0x100, *program)
    struct.pack_into("<2I", data, 0x300, 0xE2800001, 0xE12FFF1E)
    struct.pack_into("<2H", data, 0x320, 0x3001, 0x4770)
    rom.write_bytes(data)
    return rom, bios


def run(directory, binaries, retail):
    generated, bios = fixture(directory)
    rom = retail or generated
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(directory / "home"),
        EMUCAP_GBA_BIOS=str(bios),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    w = Witness(directory, env, binaries / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        handle = w.launch_frozen("gba", rom)
        st = w.call("status")
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=st["capability_revision"],
                arguments=dict(
                    origin="launch_first_instruction",
                    frames=1,
                    event_classes=guest.CLASSES,
                    output_root=str(directory),
                ),
            ),
        )
        assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
        bundle = Path(ref["bundle_path"])
        rows = [
            r["payload"]
            for path in sorted((bundle / "events").glob("*.ndjson"))
            for line in path.open()
            if (r := json.loads(line))["class"] == guest.CPU
        ]

        def query(pc, image=rom, digest=ref["manifest_sha256"], success=True, typed=False):
            p = subprocess.run(
                [
                    binaries / "emucap",
                    "lookup-gba-gamepak-fetch",
                    bundle,
                    "--manifest-sha256",
                    digest,
                    "--rom",
                    image,
                    "--address",
                    hex(pc),
                    *(["--typed"] if typed else []),
                ],
                capture_output=True,
                text=True,
            )
            assert (p.returncode == 0) == success, p.stderr
            if success:
                return json.loads(p.stdout)

        first = query(BASE)
        assert (
            first["instruction_records"] == len(rows)
            and first["arm"]["matched"]["count"] > 0
        )
        assert first["arm"]["location"]["original_opcode"] == int.from_bytes(
            rom.read_bytes()[:4], "little"
        )
        assert first["differing_dispatches"] == 0
        entry = query(BASE, typed=True)["typed"]
        assert entry and entry[0]["interpretation"]["status"] == "decoded"
        entry_index = next(i for i, row in enumerate(rows) if row["pc"] == BASE)
        next_pc = rows[entry_index + 1]["pc"]
        assert entry[0]["interpretation"]["direct_target_pc"] == next_pc
        if not retail:
            assert entry[0]["interpretation"]["direct_target_pc"] == BASE + 0x100
            assert query(RAM, typed=True)["typed"] == []
            for pc in (BASE + 0x304, BASE + 0x322):
                ctx, = query(pc, typed=True)["typed"]
                assert ctx["bytes_le"] == ("1eff2fe1" if pc == BASE + 0x304 else "7047")
                assert bool(ctx["cpsr_mode_and_t"] & 32) == (pc == BASE + 0x322)
                assert ctx["interpretation"]["indirect_target"]
            for pc in (BASE + 0x300, 0x0A000300, 0x0C000300, BASE + 0x300300):
                arm = query(pc)["arm"]
                assert (
                    arm["location"]["file_offset"] == 0x300
                    and arm["matched"]["count"] == 1
                )
                assert arm["matched"]["first"]["opcode"] == 0xE2800001
            thumb = query(BASE + 0x320)["thumb"]
            assert (
                thumb["matched"]["count"] == 1
                and thumb["location"]["original_opcode"] == 0x3001
            )
            ram = query(RAM)["arm"]
            assert (
                ram["location"]["file_offset"] is None and ram["unmapped"]["count"] == 2
            )
            assert [ram["unmapped"][k]["opcode"] for k in ("first", "last")] == [
                0xE3A00007,
                0xE3A00009,
            ]
            assert [r["r0"] for r in rows if r["pc"] == RAM + 4] == [7, 9]
            query(BASE, digest="0" * 64, success=False)
            wrong = directory / "wrong.gba"
            raw = bytearray(rom.read_bytes())
            raw[-1] ^= 1
            wrong.write_bytes(raw)
            query(BASE, image=wrong, success=False)
        return dict(
            server=st.get("server_build"),
            retail=bool(retail),
            manifest=ref["manifest_sha256"],
            image=first["rom_sha256"],
            records=len(rows),
            typed_entry=entry,
            actual_next_pc=next_pc,
            matched=first["matching_dispatches"],
            different=first["differing_dispatches"],
            unmapped=first["unmapped_dispatches"],
        )
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--retail", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-gba-gamepak-") as tmp:
        print(json.dumps(run(Path(tmp), args.bin.resolve(), args.retail), indent=2))
