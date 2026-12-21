#!/usr/bin/env python3
"""Compare original cartridge bytes with actual ARM/Thumb code before and after guest writes."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
from direct_entry import run
from processor_clock import ROOT, cartridge


def guest(cpu):
    base=(0x02000000,0x03800000)[cpu]
    scratch=(0x02018000,0x03804000)[cpu]
    words=[]; literals=[]; branches=[]
    def load(reg,word):
        literals.append((len(words),word))
        words.append(0xE59F0000|(reg<<12))
    def call_target():
        branches.append(len(words))
        words.append(0xEB000000)
    # Start with a Thumb LDR and BX. The destination address enters ARM mode.
    prefix=struct.pack("<HHI",0x4800,0x4700,base+8)
    load(4,None)
    load(5,0xE3A00002)
    call_target()
    words.append(0xE5845000)
    call_target()
    load(4,scratch)
    load(5,0xE3A03009)
    words.append(0xE5845000)
    load(5,0xE12FFF1E)
    words.extend([0xE5845004,0xE1A0E00F,0xE12FFF14])
    if cpu==0:
        words.append(0xEE070F90)
    else:
        load(4,0x04000301)
        words.extend([0xE3A05080,0xE5C45000])
    words.append(0xEAFFFFFE)
    target=len(words)
    address=base+len(prefix)+4*target
    words.extend([0xE3A00001,0xE12FFF1E])
    for i in branches:
        words[i]|=(target-i-2)&0xffffff
    for i,val in literals:
        words[i]|=(len(words)-i-2)*4
        words.append(address if val is None else val)
    return prefix+struct.pack("<"+"I"*len(words),*words),address,scratch


def query(args,ref,media,address,success=True):
    r=subprocess.run([args.lookup,"lookup-nds-executable-fetch",ref["bundle_path"],
           "--manifest-sha256",ref["manifest_sha256"],"--rom",media,"--address",hex(address)],
           capture_output=True,text=True)
    if not success:
        assert r.returncode and "differs from launch" in r.stderr,r.stderr
        return
    assert r.returncode==0,r.stderr
    result=json.loads(r.stdout)
    assert result["native_last_writer_observed"] is False
    return result


def capture(args,label,media,parts):
    if args.reuse_captures:
        return json.loads((args.reuse_captures/label/"result.json").read_text())
    return run(args,args.output/label,media,parts)


def exercise(args):
    args.output.mkdir(parents=True,exist_ok=False)
    rom=args.output/"mixed.nds"
    fixture=[guest(cpu) for cpu in range(2)]
    cartridge(rom,[f[0] for f in fixture],thumb_entries=(True,True))
    ref=capture(args,"generated",rom,[1,1])["refs"]
    samples=[]
    for cpu,(_,target,scratch) in enumerate(fixture):
        base=(0x02000000,0x03800000)[cpu]
        lane=("arm9","arm7")[cpu]
        for address,width,mask_counts in [(base+2,2,{lane:1}),
                                         (target,4,{lane:1,"no_full_raw_match":1}),
                                         (scratch,4,{"no_full_raw_match":1})]:
            res=query(args,ref[0],rom,address)
            group=next(g for g in res["groups"] if g["cpu"]==lane)
            assert group["width"]==width
            assert {k:v["count"] for k,v in group["observations"].items()}==mask_counts,group
            if address==scratch:
                assert not group["header_candidates"]
            else:
                cand,=group["header_candidates"]
                offset=(0x400,0x800)[cpu]+address-base
                assert cand["file_byte_offsets"]==list(range(offset,offset+width))
            if address==target:
                assert group["observations"]["no_full_raw_match"]["first"]["opcode"]==0xE3A00002
                assert group["header_candidates"][0]["raw_opcode"]==0xE3A00001
            samples.append(res)
        assert query(args,ref[0],rom,base+0x1550)["hits"]==0
    assert not query(args,ref[1],rom,fixture[0][1])["hits"]
    changed=args.output/"different.nds"
    image=bytearray(rom.read_bytes());image[-1]^=1;changed.write_bytes(image)
    query(args,ref[0],changed,fixture[0][1],False)
    # Both header segments claim the same shared main RAM words. ARM7 loads second.
    # The same opcode in both candidates must still yield two nominal coordinates.
    shared=args.output/"shared.nds"
    base=0x02000000
    arm9=bytearray(0x28)
    struct.pack_into("<II",arm9,0,0xe1a00000,0xe1a02002)
    struct.pack_into("<II",arm9,0x20,0xee070f90,0xeafffffe)
    arm7=struct.pack("<7I",0xe3a00005,0xe1a02002,0xe59f4008,0xe3a05080,
                     0xe5c45000,0xeafffffe,0x04000301)
    cartridge(shared,[arm9,arm7],load_addresses=(base,base),entry_addresses=(base+0x20,base))
    overlap=capture(args,"overlap",shared,[1])["refs"][0]
    for addr,mask in [(base,"arm7"),(base+4,"arm9_and_arm7")]:
        res=query(args,overlap,shared,addr)
        g=next(g for g in res["groups"] if g["cpu"]=="arm7")
        assert len(g["header_candidates"])==2 and set(g["observations"])=={mask},g
        samples.append(res)
    if args.stock:
        args.content=args.stock
        game=capture(args,"title",args.stock,[1])
        loc=next(r["bundle_path"] for r in game["refs"])
        # Sample an executed non-entry instruction in each lane with actual header overlap.
        with args.stock.open("rb") as header: data=header.read(64)
        target={}
        for file in sorted((Path(loc)/"events").glob("*.ndjson")):
            with file.open() as entries:
                for line in entries:
                    e=json.loads(line)
                    if e["class"]!="nds_scheduler_instruction":continue
                    p=e["payload"];cpu=p["cpu_id"];offset,entry,base,size=struct.unpack_from("<4I",data,32+16*cpu)
                    if cpu not in target and p["pc"]!=entry&~1 and base<=p["pc"]<=base+size-p["width"]:
                        target[cpu]=(p["pc"],offset+p["pc"]-base)
                    if len(target)==2:break
            if len(target)==2:break
        assert len(target)==2,target
        for cpu,(addr,offset) in sorted(target.items()):
            res=query(args,game["refs"][0],args.stock,addr)
            g=next(g for g in res["groups"] if g["cpu"]==("arm9","arm7")[cpu])
            assert any(c["file_byte_offsets"][0]==offset for c in g["header_candidates"])
            samples.append(res)
    (args.output/"summary.json").write_text(json.dumps(samples,indent=2)+"\n")


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin-dir",type=Path,default=ROOT/"target/release")
    p.add_argument("--binary",type=Path)
    p.add_argument("--lookup",required=True,type=Path)
    p.add_argument("--output",type=Path,required=True)
    p.add_argument("--stock",type=Path)
    p.add_argument("--reuse-captures",type=Path,help="verify retained bundle references with this CLI")
    args=p.parse_args()
    args.content=None;args.cli=None
    exercise(args)
