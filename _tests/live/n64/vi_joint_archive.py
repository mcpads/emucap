#!/usr/bin/env python3
"""Compare native R4300 and cxd4 task intervals at actual VI parks."""
import argparse
import json
import os
import runpy
import struct
import subprocess
import tempfile
from pathlib import Path

from dispatch_recording import ROOT, Witness, free_port, campaign
from rsp_compact import reject_changed_rsp, tiny_lanes
from vi_archive import position, STOCK_SHA256

PARENT="n64_rsp_r4300_vi_fence"
BOUNDARY="n64_rsp_task_vi_boundary"
RSP="n64_rsp_instruction_block"
CPU="n64_r4300_instruction_block"
TASK="n64_rsp_task"
CLASSES=["frame_boundary",RSP,PARENT,TASK,BOUNDARY,CPU,"frame_completed"]


def generated(rom):
    # Keep the known VI handler and wait loop. Route the reset entry through a
    # small routine installing eight copies of ADDIU r1,r1,1; BREAK in IMEM.
    module=runpy.run_path(str(Path(__file__).with_name("vi-render-campaign.py")))
    module["cartridge"](rom)
    data=bytearray(rom.read_bytes())
    first,=struct.unpack_from(">I",data,0x40)
    setup=[first,0x3c132421,0x36730001,0x2414000d]
    for pair in range(8):
        setup += [0xad131000+8*pair,0xad141004+8*pair]
    # First R4300 instruction is LUI r8,0xa400. Return to original +4.
    setup += [0x08000000|((0xa4000044>>2)&0x03ffffff),0]
    struct.pack_into(">II",data,0x40,0x08000000|((0xa4000500>>2)&0x03ffffff),0)
    # The overwritten delay-slot instruction LUI r9,0xa000 is reexecuted after return.
    struct.pack_into(">I",data,0x44,0x3c09a000)
    struct.pack_into(f">{len(setup)}I",data,0x500,*setup)
    old=struct.pack(">II",0x340d0005,0xad8d0010)
    loc=data.index(old);struct.pack_into(">I",data,loc,0x340d010d)
    rom.write_bytes(data)


def capture(a,root,media,parts,active):
    root.mkdir()
    env=dict(os.environ,EMUCAP_REPO_ROOT=str(a.repo),EMUCAP_PORT=str(free_port()),EMUCAP_EMU_HOME=str(root/"home"))
    for k in ("EMUCAP_M64P_ROOT","EMUCAP_M64P_BIN","EMUCAP_N64_TRACE_VI","EMUCAP_N64_RSP_LLE"):
        env.pop(k,None)
    if a.adapter:env["EMUCAP_M64P_BIN"]=str(a.adapter)
    w=Witness(root,env,a.bin/"emucap-mcp")
    launch=None
    try:
        w.process.initialize()
        launch=w.launch_frozen("n64",media,execution_profile="rsp_lle_vi_joint_repeatable")
        st=w.call("status")
        cap=st["recording_capability"]
        assert cap.get("event_order") is None and set(cap["default_event_classes"])==set(CLASSES),cap
        w.call("step",dict(unit="vertical_interrupts",count=2 if active else 15))
        refs=[];windows=[]
        for n in parts:
            before=position(w);rsp0=w.call("get_state")["rsp_position"]
            ref=w.call("debug",dict(operation="record_window",known_capability_revision=st["capability_revision"],
                arguments=dict(origin="next_vertical_interrupt",frames=n,event_classes=CLASSES,output_root=str(root))))
            assert ref["integrity"]=="complete",ref
            after=position(w);rsp1=w.call("get_state")["rsp_position"]
            check=json.loads(subprocess.check_output([a.bin/"emucap","verify-instruction-trace",ref["bundle_path"],"--manifest-sha256",ref["manifest_sha256"]]))
            assert after["vi"]-before["vi"]==n and after["next"]-before["next"]==check["joint_r4300_instructions"]>0
            rows=rsp1["next_ordinal"]-rsp0["next_ordinal"]
            tasks=rsp1["lle_tasks"]-rsp0["lle_tasks"]
            assert rows==check["instruction_records"] and tasks==check["rsp_task_records"]
            if active:
                assert rows==2*tasks and tasks==n,(rows,tasks,n)
            else:
                assert rows==tasks==0 and after["rendered"]==before["rendered"]
            windows.append(dict(vi=[before["vi"],after["vi"]],cpu=check["joint_r4300_instructions"],
                rsp=rows,tasks=tasks,parent=check["rsp_r4300"]))
            refs.append(ref)
        receipt=campaign(a.bin/"emucap",root,refs)
        if active:
            rsp,cpu,tasks=tiny_lanes(root/"campaign.jsonl")
            assert [struct.unpack_from("<I",bank,4)[0] for _,_,bank in rsp] == [0x24210001,13]*len(tasks)
            for idx,task in enumerate(tasks):
                pair=rsp[idx*2:idx*2+2]
                assert [r[0] for r in pair]==list(range(task["first_ordinal"],task["end_ordinal"]))
                assert [r[1] for r in pair]==[r[0] for r in pair]
                values=[struct.unpack_from("<I",r[2],16)[0] for r in pair]
                assert values[1]==values[0]+1
                owner=next(row for row in cpu if row[0]==task["r4300_ordinal"])
                assert owner[1]==task["r4300_dispatch_tick"] and struct.unpack_from("<I",owner[2],8)[0]==task["r4300_opcode"]==0xad8d0010
        return dict(windows=windows,receipt=receipt,server=st["server_build"])
    finally:
        if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
        w.process.close()


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo",type=Path,default=ROOT)
    p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--adapter",type=Path)
    p.add_argument("--stock-rom",type=Path,required=True)
    p.add_argument("--output",type=Path,required=True)
    a=p.parse_args()
    import hashlib
    assert hashlib.sha256(a.stock_rom.read_bytes()).hexdigest()==STOCK_SHA256
    with tempfile.TemporaryDirectory(prefix="rsp-vi-joint-") as folder:
        base=Path(folder);rom=base/"vi.z64";generated(rom)
        results={}
        for tag,media in [("generated",rom),("postrender",a.stock_rom)]:
            root=base/tag;root.mkdir()
            part=capture(a,root/"split",media,[1,1],tag=="generated")
            whole=capture(a,root/"whole",media,[2],tag=="generated")
            comp=json.loads(subprocess.check_output([a.bin/"emucap","compare-instruction-campaigns",root/"split/campaign.jsonl",root/"whole/campaign.jsonl"]))
            results[tag]=dict(split=part,whole=whole,comparison=comp["dispatch_sha256"])
            if tag=="generated":
                results[tag]["rejections"]={name:reject_changed_rsp(a.bin/"emucap",root,name) for name in ("ordinal_tick","owner")}
        a.output.write_text(json.dumps(results,indent=2)+"\n")


if __name__=="__main__":main()
