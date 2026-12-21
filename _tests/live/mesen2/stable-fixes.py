#!/usr/bin/env python3
"""Exercise Mesen's GBA register, callback and SNES SPC save paths with generated ROMs."""
import argparse
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from snes_spc_fixture import build_port_fixture
from support import ROOT, default_binary


def gba_fixture():
    # ARM7TDMI, ARM mode. Branch past the cartridge header.
    header = struct.pack("<I", 0xEA00002E).ljust(0xC0, b"\0")
    program = [
        0xE59F103C, 0xE59F203C, 0xE59F303C,  # r1 = KEYCNT, r2 = first pattern, r3 = EWRAM mirror
        0xE1C120B0, 0xE1D140B0, 0xE1C340B0,  # strh, ldrh, strh to mirror
        0xE5D15000, 0xE5C35002,              # copy low byte
        0xE5D16001, 0xE5C36003,              # copy high byte
        0xE59F2020, 0xE1C120B0, 0xE1D140B0, 0xE1C340B4,  # repeat halfword with second pattern
        0xE3A0005A, 0xE5C30006, 0xEAFFFFFE,  # store completion marker and spin
        0x04000132, 0x43FF, 0x02040100, 0x8201,
    ]
    return (header + struct.pack(f"<{len(program)}I", *program)).ljust(32768, b"\0")


GBA = """
local physical, aliases, bus = {}, {}, {}
local ram = emu.memType.gbaExtWorkRam
emu.addMemoryCallback(function(offset, value, address)
  table.insert(physical, string.format("%x", offset))
  table.insert(aliases, string.format("%x", address))
end, emu.callbackType.write, 0x100, 0x106, emu.cpuType.gba, ram)
emu.addMemoryCallback(function(address, value, ...)
  assert(select("#", ...) == 0)
  table.insert(bus, string.format("%x", address))
end, emu.callbackType.write, 0x02040100, 0x02040106, emu.cpuType.gba, emu.memType.gbaMemory)
local frame = 0
emu.addEventCallback(function()
  frame = frame + 1
  if frame == 4 then
    local bytes = {}
    for i = 0x100, 0x106 do table.insert(bytes, string.format("%02x", emu.read(i, ram))) end
    emit("key " .. table.concat(bytes, " "))
    emit("offsets " .. table.concat(physical, " "))
    emit("aliases " .. table.concat(aliases, " "))
    emit("bus " .. table.concat(bus, " "))
    emu.stop(0)
  end
end, emu.eventType.endFrame)
"""

SPC = """
local phase, frame, early, hits = "start", 0, nil, 0
local function report(label)
  emit(string.format("%s %02x %d", label, emu.read(0x20, emu.memType.spcRam), hits))
end
emu.addMemoryCallback(function()
  hits = hits + 1
end, emu.callbackType.exec, 0x403, 0x403, emu.cpuType.spc, emu.memType.spcMemory)
emu.addMemoryCallback(function()
  if phase == "start" then
    if cold then
      local f = assert(io.open(os.getenv("MESEN_TEST_STATE"), "rb"))
      local state = f:read("*a")
      f:close()
      phase = "cold"
      assert(emu.loadSavestate(state))
      report("loaded")
    else
      early = assert(emu.createSavestate())
      phase = "first"
    end
  elseif phase == "rewind" then
    local f = assert(io.open(os.getenv("MESEN_TEST_STATE"), "wb"))
    f:write(assert(emu.createSavestate()))
    f:close()
    phase = "second"
    hits = 0
    assert(emu.loadSavestate(early))
  end
end, emu.callbackType.exec, 0, 0xffffff, emu.cpuType.snes, emu.memType.snesMemory)
emu.addEventCallback(function()
  frame = frame + 1
  if frame == 5 then
    report(phase)
    if cold then emu.stop(0) else phase = "rewind" end
  elseif frame == 11 then
    report(phase)
    emu.stop(0)
  end
end, emu.eventType.endFrame)
"""


def check(exe, rom, name, code, expected):
    lua = rom.with_name(name + ".lua")
    result = rom.with_name(name + ".txt")
    lua.write_text(r"""
local function emit(line)
  local f = assert(io.open(os.getenv("MESEN_TEST_RESULT"), "a"))
  f:write(line, "\n")
  f:close()
end
""" + code, encoding="utf-8")
    env = dict(os.environ, MESEN_TEST_RESULT=str(result), SDL_AUDIODRIVER="dummy",
               MESEN_TEST_STATE=str(rom.with_name("halt.mss")))
    run = subprocess.run(
        [exe, "--testRunner", "--timeout=12", "--doNotSaveSettings",
         "--debug.scriptWindow.allowIoOsAccess=true", lua, rom],
        env=env, cwd=rom.parent, timeout=40, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    got = result.read_text().splitlines() if result.exists() else []
    if run.returncode or got != expected:
        raise AssertionError(f"{name} exited {run.returncode}, expected {expected}, got {got}\n"
                             + run.stdout[-2048:].decode(errors="replace"))
    print(f"PASS {name} {got}", flush=True)


def run(binary, work):
    app = work / "portable"
    shutil.copytree(binary.parent, app, ignore=shutil.ignore_patterns("settings.json", "Firmware"))
    exe = app / binary.name
    settings = json.loads((ROOT / "adapters/mesen2/portable-settings.json").read_text())
    settings["Debug"]["ScriptWindow"]["AllowNetworkAccess"] = False
    (app / "settings.json").write_text(json.dumps(settings))
    (app / "Firmware").mkdir(exist_ok=True)
    # Jump directly to the cartridge entry point. No external BIOS is used.
    stub = struct.pack("<II", 0xE51FF004, 0x08000000)
    (app / "Firmware/gba_bios.bin").write_bytes(stub.ljust(16384, b"\0"))
    gba = work / "key.gba"
    gba.write_bytes(gba_fixture())
    addresses = "2040100 2040102 2040103 2040104 2040106"
    check(exe, gba, "keycnt", GBA, [
        "key ff 43 ff 43 01 82 5a", "offsets 100 102 103 104 106",
        "aliases " + addresses, "bus " + addresses,
    ])
    for halt, opcode in (("stop", 0xFF), ("sleep", 0xEF)):
        folder = work / halt
        folder.mkdir()
        # MOV $20,#$42 / halt / MOV $20,#$99 / BRA -2. The second store must never run.
        program = bytes([0x8F, 0x42, 0x20, opcode, 0x8F, 0x99, 0x20, 0x2F, 0xFE])
        build_port_fixture(folder, program, "Loop:\n  bra Loop")
        rom = folder / "fixture.sfc"
        check(exe, rom, halt + "-rewind", "local cold = false\n" + SPC, ["first 42 1", "second 42 1"])
        check(exe, rom, halt + "-reload", "local cold = true\n" + SPC, ["loaded 42 0", "cold 42 0"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mesen-fixture-") as temp:
        run(args.binary.resolve(strict=True), Path(temp).resolve())
