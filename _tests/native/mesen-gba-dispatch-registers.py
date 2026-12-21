#!/usr/bin/env python3
"""Drive Mesen's native ARM7 execution callback through every register bank and BX Thumb."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

BASE = 0x08000000
BANKS = {"fiq": 0x11, "irq": 0x12, "svc": 0x13, "abt": 0x17, "und": 0x1B}
KEYS = (["pc", "opcode", "width", "cpsr", "spsr", "spsr_valid"] +
        [f"r{i}" for i in range(16)] +
        [f"r{i}_{b}" for b in ("usr", "fiq") for i in range(8, 15)] +
        [f"r{i}_{b}" for b in ("irq", "svc", "abt", "und") for i in (13, 14)] +
        [f"spsr_{b}" for b in BANKS])


def cartridge(path):
    program = bytearray()
    checks = []

    def emit(word, width=4, **expected):
        checks.append(dict(pc=BASE + len(program), opcode=word, width=width,
                           r15=BASE + len(program) + width * 2, **expected))
        program.extend(word.to_bytes(width, "little"))

    # Skip the header (the private BIOS is present and SkipBootScreen is selected).
    emit(0xEA00002E)
    program.extend(bytes(0xC0 - len(program)))
    emit(0xE321F0DF)  # MSR CPSR_c, #system|I|F
    emit(0xE3A08102)  # MOV r8, #0x80000000 (unsigned Lua range)
    emit(0xE3A0D055)
    emit(0xE3A0E056)
    saved = dict(r8_usr=0x80000000, r13_usr=0x55, r14_usr=0x56)
    for i, (bank, mode) in enumerate(BANKS.items()):
        emit(0xE321F0C0 | mode, **saved)
        emit(0xE36FF000 | mode)  # MSR SPSR_fsxc, #mode
        if bank == "fiq":
            for r in range(8, 13):
                emit(0xE3A00000 | r << 12 | r + 0x40)
                saved[f"r{r}_fiq"] = r + 0x40
        emit(0xE3A0D000 | (0x61 + i))
        emit(0xE3A0E000 | (0x71 + i))
        saved.update({f"r13_{bank}": 0x61 + i, f"r14_{bank}": 0x71 + i, f"spsr_{bank}": mode})
        emit(0xE1A00000, cpsr=0xC0 | mode, spsr=mode, spsr_valid=1,
             r13=0x61 + i, r14=0x71 + i, **saved)
    for mode, active in [(0x1F, "usr"), (0x11, "fiq"), (0x12, "irq"), (0x10, "usr")]:
        emit(0xE321F0C0 | mode, **saved)
        emit(0xE1A00000, cpsr=0xC0 | mode, spsr=0 if active == "usr" else mode,
             spsr_valid=int(active != "usr"), r8=saved["r8_fiq" if active == "fiq" else "r8_usr"],
             r13=saved[f"r13_{active}"], r14=saved[f"r14_{active}"], **saved)
    emit(0xE3A01402)  # MOV r1, #0x02000000
    emit(0xE28F0001)  # ADD r0, pc, #1
    emit(0xE12FFF10)  # BX r0
    emit(0x2242, 2, cpsr=0xF0, spsr_valid=0, **saved)  # MOVS r2, #0x42
    emit(0x780B, 2)  # LDRB r3, [r1] (exercise a real non-exec callback)
    emit(0xE7FE, 2, r2=0x42, cpsr=0xF0, **saved)
    program.extend(bytes(32768 - len(program)))
    path.write_bytes(program)
    return checks


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(binary, bios, output):
    output.mkdir()
    source = next((p for p in binary.parents if p.suffix == ".app"), binary.parent)
    dest = output / source.name
    shutil.copytree(source, dest, symlinks=True)
    exe = dest / binary.relative_to(source)
    settings = json.loads((Path(__file__).resolve().parents[2] /
                           "adapters/mesen2/portable-settings.json").read_text())
    settings["Gba"] = {"SkipBootScreen": True}
    (exe.parent / "settings.json").write_text(json.dumps(settings))
    firmware = exe.parent / "Firmware"
    firmware.mkdir(exist_ok=True)
    shutil.copyfile(bios, firmware / "gba_bios.bin")
    rom = output / "banks.gba"
    expected = cartridge(rom)
    trace = output / "trace.tsv"
    script = output / "banks.lua"
    script.write_text("""
local out = assert(io.open(%s,"w"))
local keys = {%s}
assert(not pcall(emu.getGbaRegisters))
local rejectedRead = false
emu.addMemoryCallback(function()
  rejectedRead = not pcall(emu.getGbaRegisters)
end, emu.callbackType.read, 0x02000000, 0x02000000, emu.cpuType.gba)
local n = 0
local done = false
emu.addMemoryCallback(function(pc)
  if done then return end
  local s = emu.getGbaRegisters()
  assert(s.pc == pc)
  n = n + 1
  local values = {}
  for i,k in ipairs(keys) do
    assert(s[k] ~= nil)
    values[i] = tostring(s[k])
  end
  out:write(table.concat(values,"\\t"),"\\n")
  out:flush()
  if n == %d then assert(rejectedRead) done = true out:close() emu.stop(0) end
end,emu.callbackType.exec,0x08000000,0x08000200,emu.cpuType.gba)
emu.addEventCallback(function() assert(not pcall(emu.getGbaRegisters)) end, emu.eventType.startFrame)
""" % (json.dumps(str(trace)), ",".join(map(json.dumps, KEYS)), len(expected)))
    result = subprocess.run([exe, "--testRunner", "--timeout=10",
                             "--gba.skipBootScreen=true", script, rom], capture_output=True, timeout=30)
    (output / "native.log").write_bytes(result.stdout + result.stderr)
    result.check_returncode()
    actual = []
    for line in trace.read_text().splitlines():
        actual.append({k: int({"true": "1", "false": "0"}.get(v, v))
                       for k, v in zip(KEYS, line.split("\t"), strict=True)})
    assert len(expected) == len(actual)
    for i, (check, row) in enumerate(zip(expected, actual)):
        for key, value in check.items():
            assert row[key] == value, (i, hex(row["pc"]), key, hex(row[key]), hex(value))
    core = next(p for p in exe.parent.iterdir() if p.name in ("MesenCore.dylib", "MesenCore.dll", "MesenCore.so"))
    summary = {"managed_assembly_sha256": digest(exe.parent / "Mesen.dll"),
               "native_core_sha256": digest(core), "dispatches": len(actual), "fields": KEYS, "binary_sha256": digest(exe),
               "bios_sha256": digest(bios), "rom_sha256": digest(rom), "trace_sha256": digest(trace)}
    (output / "result.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "bios", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    args = p.parse_args()
    run(args.binary.resolve(strict=True), args.bios.resolve(strict=True), args.output.resolve())
