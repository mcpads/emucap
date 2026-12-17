#!/usr/bin/env python3
"""Run all short Xbox Jcc predicates in real and protected mode from the MCPX reset boundary."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from cold_dispatch import Witness, decoded_rows, fixture, free_port


PREDICATES = (
    "OF", "!OF", "CF", "!CF", "ZF", "!ZF", "CF || ZF", "!CF && !ZF",
    "SF", "!SF", "PF", "!PF", "SF != OF", "SF == OF", "ZF || (SF != OF)", "!ZF && (SF == OF)",
)


def run(a, mode, own):
    template = own / "template"
    subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", template, "8G"], check=True)
    fw, disc = fixture(own, template)
    (fw / "xemu_eeprom.bin").write_bytes(bytes(256))
    subprocess.run(["nasm","-f","bin",f"-DMODE={mode}",Path(__file__).with_suffix(".asm"),
                    "-o",fw / "mcpx_1.0.bin"], check=True)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(own/"home"),
               EMUCAP_REPO_ROOT=str(a.repo), EMUCAP_XEMU_FIRMWARE=str(fw), EMUCAP_XEMU_QUALIFICATION_SHIFT="3")
    env.pop("EMUCAP_XEMU_BIN",None)
    w = Witness(own, env, a.server)
    host = None
    try:
        w.process.initialize()
        host = w.launch_frozen("xbox", disc, execution_profile="instruction_recording")
        status = w.call("status")
        ref = w.call("debug",dict(operation="record_window",known_capability_revision=status["capability_revision"],
                     arguments=dict(origin="launch_first_instruction",frames=1,output_root=str(own),
                     event_classes=["frame_boundary","xbox_x86_instruction_block","xbox_x86_launch_fence","frame_completed"],
                     limits=dict(max_host_ms=120000))))
        bundle = Path(ref["bundle_path"])
        cases = {}
        for page in sorted((bundle/"events").glob("*.ndjson")):
            with page.open() as f:
                for e in map(json.loads,f):
                    if e["class"] == "xbox_x86_instruction_block":
                        for n, tick, row in decoded_rows(e,145):
                            if 0x70 <= row[28] <= 0x7f and row[29] == 1:
                                flags = struct.unpack_from("<I",row,16*4)[0] & 0x8c5
                                cases[n] = row[28] & 15, flags
        assert len(cases) == len(set(cases.values())) == 512, (len(cases),len(set(cases.values())))
        command=[a.cli,"lookup-xbox-dispatch",bundle,"--manifest-sha256",ref["manifest_sha256"],"--ordinal",",".join(map(str,cases))]
        result=json.loads(subprocess.check_output(command))
        taken=0
        for item in result["dispatches"]:
            c=item["coordinate"]
            cond, flags=cases[c["ordinal"]]
            next_pc=item["next_dispatch"]
            branch=item["conditional_successor"]
            assert branch["predicate"] == PREDICATES[cond], item
            assert bytes.fromhex(item["encoded_hex"]) == bytes([0x70+cond,1])
            assert branch["eflags"] & 0x8c5 == flags and c["cs"] == (8 if mode==32 else 0xf000)
            assert (branch["cs_eip"]["cs"],branch["cs_eip"]["eip"]) == (next_pc["cs"],next_pc["eip"]), item
            assert next_pc["eip"] == c["eip"]+(3 if branch["taken"] else 2),item
            taken+=int(branch["taken"])
        assert taken==256
        return dict(mode=mode,manifest_sha256=ref["manifest_sha256"],rows=result["instruction_records"],
            taken=taken,fallthrough=512-taken,host=host.get("host_build"),server_build=status.get("server_build"))
    finally:
        try:
            if host:w.call("stop",{"launch_id":host["launch_id"]})
        finally:w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    for name in ("repo","server","cli","output"):
        p.add_argument("--"+name,type=Path,required=True)
    a=p.parse_args()
    results=[]
    for mode in (16,32):
        with tempfile.TemporaryDirectory() as d:results.append(run(a,mode,Path(d)))
    a.output.write_text(json.dumps(results,indent=2)+"\n")
