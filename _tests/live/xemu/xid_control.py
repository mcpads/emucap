#!/usr/bin/env python3
"""Compare the 20 XID GET_REPORT bytes delivered by OHCI DMA with the requested controller state."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from instruction_count import ROOT, Witness, fixture, free_port


def run(args, work):
    firmware, disc = fixture(work, args.hdd_template)
    (firmware / "xemu_eeprom.bin").write_bytes(bytes(256))
    code = work / "xid.bin"
    subprocess.run(["nasm", "-f", "bin", Path(__file__).with_suffix(".asm"), "-o", code], check=True)
    env = dict(os.environ, EMUCAP_EMU_HOME=str(work / "home"), EMUCAP_REPO_ROOT=str(ROOT),
               EMUCAP_PORT=str(free_port()), EMUCAP_XEMU_FIRMWARE=str(firmware))
    w = Witness(work, env, args.bin / "emucap-mcp")
    session = None
    observed = []
    try:
        w.process.initialize()
        # The XID report is observable under ordinary control on every host.
        # Keep exercising the recording profile where it is available.
        profile = "instruction_recording" if sys.platform == "darwin" else None
        session = w.launch_frozen("xbox", disc, execution_profile=profile)
        assert session["launched"]
        w.call("step", {"unit": "instructions", "count": 4})
        w.call("write_memory", {"memory_type": "main", "address": 0x700, "hex": code.read_bytes().hex()})
        previous = 8  # initialization issues eight control transfers before the first input report
        for buttons, axes, digital, analog, sticks in [
            ([], {}, 0, [0]*8, [0]*4),
            (["up", "start", "a", "white"], {"left_x": -1234, "left_trigger": 16384},
             0x11, [255, 0, 0, 0, 0, 255, 128, 0], [-1234, 0, 0, 0]),
            (["left", "b", "black"], {"right_y": 4321, "right_trigger": 32767},
             4, [0, 255, 0, 0, 255, 0, 0, 255], [0, 0, 0, 4321]),
            ([], {}, 0, [0]*8, [0]*4),
        ]:
            w.call("debug", {"known_capability_revision": w.call("status")["capability_revision"],
                             "operation": "set_input", "arguments": {"buttons": buttons, "axes": axes}})
            w.call("step", {"unit": "frames", "count": 2})
            def read(address, length):
                return bytes.fromhex(w.call("read_memory", {"memory_type": "main", "address": address,
                                                            "length": length})["hex"])
            count = int.from_bytes(read(0x5000, 4), "little")
            report = read(0x3400, 20)
            assert count > previous, (count, previous)
            assert report == struct.pack("<BBH8B4h", 0, 20, digital, *analog, *sticks), report.hex()
            previous = count
            observed.append({"completed_transfers": count, "report": report.hex()})
    finally:
        try:
            if session and session.get("launch_id"):
                w.call("stop", {"launch_id": session["launch_id"]})
        finally:
            w.process.close()
    return observed


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--hdd-template", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-xid-reports-") as tmp:
        result = run(args, Path(tmp).resolve())
    args.output.write_text(json.dumps(result, indent=2) + "\n")
