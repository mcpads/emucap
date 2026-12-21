#!/usr/bin/env python3
"""Qualify observable DMA IRQ requests, CPU acceptances and ambiguous pending flags."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
from dma_recording import CPU, ROOT, run, refuse_forgery

EVENT="nds_dma_irq_transition"
FENCE="nds_dma_irq_fence"
CLASSES=["frame_boundary",CPU,CPU+"_fence",EVENT,FENCE,"frame_completed"]


def check_window(rows,receipt,mode):
    events=[e["payload"] for e in rows if e["class"]==EVENT]
    span=receipt["nds_dma_irq"]
    assert span["end_sequence"]-span["first_sequence"]==len(events)
    for p in events:
        cpu=p["cpu_id"]
        bit=1<<(8+(0,2)[cpu])
        if p["kind"]==0:
            assert p["channel"]==(0,2)[cpu]
            assert p["irq_requested"]==(mode!="irq_off")
            assert p["if_after"]==p["if_before"]|(bit if p["irq_requested"] else 0)
            if mode=="ie_masked": assert not p["ie"]&bit
        if p["kind"]==2 and p["source_sequence_plus_one"]:
            assert mode=="enabled" and p["ie"]&p["if_before"]==bit
            assert (p["vector_pc"],p["vector_opcode"])==((0xffff0018,0xea000095),(0x18,0xea000000))[cpu]


def check_campaign(cli,out,campaign,mode,label,refs):
    span=campaign["nds_dma_irq"]
    frames=campaign["f_end"]-campaign["f_start"]
    assert span["completions"]==([0,0] if mode=="disabled" else [frames]*2),span
    assert span["irq_requests"]==([0,0] if mode in ("disabled","irq_off") else [frames]*2),span
    assert span["uniquely_linked"]==([frames]*2 if mode=="enabled" else [0,0]),span
    if mode=="coalesced":
        assert span["cpu_acceptances"]==[3,3] and span["acknowledgments"]==[1,1],span
    if label=="whole":
        for field in ("source_sequence_plus_one","interrupted_pc","vector_opcode"):
            refuse_forgery(cli,out,refs[0],EVENT,field,1,lambda p:p["source_sequence_plus_one"]>0)
        refuse_forgery(cli,out,refs[0],FENCE,"native_count",1)


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path)
    p.add_argument("--repo",type=Path,default=ROOT)
    p.add_argument("--bin-dir",type=Path,required=True)
    p.add_argument("--output",type=Path,required=True)
    args=p.parse_args()
    self=sys.modules[__name__]
    split=run(args,"split",True,[1,1],self,"enabled")
    whole=run(args,"whole",True,[2],self,"enabled")
    (args.output/"comparison.json").write_bytes(subprocess.check_output(
            [args.bin_dir/"emucap","compare-instruction-campaigns",split,whole]))
    for mode in ("ie_masked","disabled","irq_off","coalesced"):
        run(args,mode,mode!="disabled",[2],self,mode)
