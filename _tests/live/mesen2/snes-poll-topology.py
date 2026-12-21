#!/usr/bin/env python3
"""Check actual SNES devices, physical latch counts and recording advertisement."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[3]
CASES = {
    "single": ("SnesController", "None", True, 2),
    "two": ("SnesController", "SnesController", False, 2),
    "first_hub": ("Multitap", "None", False, 0),
    "second_hub": ("SnesController", "Multitap", False, 2),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / "two-latches.sfc"
    importlib.import_module("snes-poll-recording").fixture(rom)
    source = args.binary.resolve()
    app = out / "portable"
    shutil.copytree(source.parent, app, symlinks=True)
    shutil.copyfile(ROOT / "adapters/mesen2/portable-settings.json", app / "settings.json")
    binary = app / source.name
    identity = json.loads((app / "emucap-mesen-build.json").read_bytes())["runtime_components"]
    for case, (first, second, supported, count) in CASES.items():
        test = out / case
        test.mkdir()
        script = test / "inspect.lua"
        script.write_text(
            '''local dir = os.getenv("EMUCAP_TEST_ADAPTER")
package.path = dir .. "/?.lua;" .. package.path
local ctrl = require("emucap_controller_polls").new(emu, "snes", "native-fixture", function(x) return x end)
local source = require("emucap_snes_poll_recording").new(emu, ctrl)
local recording = require("emucap_recording")
recording.poll = source
local function has_class()
  local cap = recording.capability(function(x) return x end, true, true, true, true, nil, false, true, "snes", true, true, true)
  for _, c in ipairs(cap.event_classes) do if c.id == source.fence then return true end end
  return false
end
local prev
emu.addEventCallback(function()
  local n = emu.getControllerPolls(0,0)
  if prev ~= nil then
    local function pad(port, sub) return emu.getInput(port, sub).a ~= nil end
    local f = assert(io.open(os.getenv("EMUCAP_TEST_REPORT"), "w"))
    local result = {generation=n.snes_topology_generation, native=n.snes_single_standard_pad,
      recorded=has_class(), opened=pcall(source.open), readable=ctrl.read({}), count=n.last_sequence-prev,
      first=pad(0,0), first_sub1=pad(0,1), second=pad(1,0), second_sub1=pad(1,1)}
    local fields = {}
    for name, value in pairs(result) do fields[#fields+1] = string.format('"%s":%s', name, tostring(value)) end
    f:write("{" .. table.concat(fields, ",") .. "}")
    f:close()
    emu.stop(0)
  end
  prev = n.last_sequence
end, emu.eventType.endFrame)
'''
        )
        report = test / "observed.json"
        cmd = [
            str(binary), "--testRunner", "--timeout=8",
            "--debug.scriptWindow.allowIoOsAccess=true", "--donotSaveSettings",
            f"--snes.port1.type={first}", f"--snes.port2.type={second}",
            "--snes.port1a.type=SnesController", "--snes.port1b.type=SnesController",
            "--snes.port2a.type=SnesController", "--snes.port2b.type=SnesController",
            str(script), str(rom),
        ]
        env = dict(os.environ, HOME=str(test), XDG_CONFIG_HOME=str(test), EMUCAP_TEST_ADAPTER=str(ROOT / "adapters/mesen2"), EMUCAP_TEST_REPORT=str(report))
        with (test / "native.log").open("wb") as log:
            subprocess.run(cmd, env=env, cwd=test, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=20)
        extracted = app / identity["native_core"]
        assert hashlib.sha256(extracted.read_bytes()).hexdigest() == identity["native_core_sha256"]
        actual = json.loads(report.read_bytes())
        assert actual["generation"] > 0 and actual["count"] == count, actual
        assert all(actual[k] is supported for k in ("native", "recorded", "opened", "readable")), actual
        assert actual["first"] and actual["second"] == (second != "None"), actual
        assert actual["first_sub1"] == (first == "Multitap") and actual["second_sub1"] == (second == "Multitap"), actual
        print(case, actual)


if __name__ == "__main__":
    main()
