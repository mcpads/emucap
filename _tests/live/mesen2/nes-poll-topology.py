#!/usr/bin/env python3
"""Exercise physical NES pad, hub and expansion ownership on one running native host."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--source", type=Path, required=True)
parser.add_argument("--core", type=Path, required=True)
parser.add_argument("--sidecar", type=Path, required=True)
parser.add_argument("--output", type=Path, required=True)
a = parser.parse_args()
out = a.output.resolve()
out.mkdir(parents=True, exist_ok=False)
core = a.core.resolve()
assert hashlib.sha256(core.read_bytes()).hexdigest() == json.loads(a.sidecar.read_text())["runtime_components"]["native_core_sha256"]
rom = out / "ports.nes"
importlib.import_module("portable-input-guests").fixture("nes",rom,None)
data=bytearray(rom.read_bytes())
# Wrap the generated NMI handler in a RAM flag read controlled by the native witness.
offset=16+0x100
data[offset+6:offset+6+0x90]=data[offset:offset+0x90]
data[offset:offset+6]=bytes.fromhex("a520 d001 40 ea")
rom.write_bytes(data)
runner=out/"topology"
subprocess.run([os.getenv("CXX","c++"),"-std=c++17","-I"+str(a.source.resolve()/"Core"),
                "-I"+str(a.source.resolve()),str(HERE/"nes-poll-topology.cpp"),str(core),"-o",str(runner)],check=True)
env=dict(os.environ, EMUCAP_TEST_ADAPTER=str(ROOT/"adapters/mesen2"),
         **{"DYLD_LIBRARY_PATH" if sys.platform=="darwin" else "LD_LIBRARY_PATH":str(core.parent)})
with (out/"topology.log").open("w") as log:
    subprocess.run([runner,out,rom,HERE/"nes-poll-topology.lua"],cwd=out,env=env,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=100)
