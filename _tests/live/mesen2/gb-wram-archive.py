"""Verify a two-frame WRAM lineage, a separately loaded save, physical CGB banks and corrupt archives."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT,Witness,free_port
from recording_copy import copy_recording
from saved_recording_checks import stage_save
base=importlib.import_module("gb-wram-writer")
CLASSES=["frame_boundary","gb_wram_bus_block","gb_wram_writer_fence","frame_completed"]

def cartridge(header,model,out):
    path=base.cartridge(header,model,out)
    data=bytearray(path.read_bytes())
    # Park on VBlank until a single host-controlled HRAM gate releases the guest.
    for pc,code in [(0x100,"00c30003"),(0x40,"d9"),(0x300,"f3 31f0df af e080 e00f 3e01 eaffff fb 00 76 f080 fe01 20f9 c35001"),
                    (0x220,"fb 00 76 cd00c1 18fa")]:
        code=bytes.fromhex(code);data[pc:pc+len(code)]=code
    data[0x14e:0x150]=b'\0\0';data[0x14e:0x150]=(sum(data)&65535).to_bytes(2,"big")
    path.write_bytes(data)
    return path

def ref(result):
    assert result["integrity"]=="complete",result
    return {k:result[k] for k in ("bundle_path","manifest_sha256")}

def cli(args,cmd,params,address=0xc100,reason=None):
    p=subprocess.run([args.bin/"emucap",cmd,*params,"--address",hex(address)],capture_output=True,text=True)
    if reason:
        assert p.returncode and reason in p.stderr,(reason,p.stderr)
        return p.stderr.strip()
    assert p.returncode==0,p.stderr
    return json.loads(p.stdout)

def lookup(args,r,address=0xc100,reason=None):
    return cli(args,"lookup-gb-wram-writer",[r["bundle_path"],"--manifest-sha256",r["manifest_sha256"]],address,reason)

def chain(args,refs,work,address=0xc100,reason=None):
    start=json.loads((Path(refs[0]["bundle_path"])/"manifest.json").read_bytes())["scope"]
    index=work/"index.jsonl"; index.write_text("".join(json.dumps(r)+"\n" for r in [dict(origin=start["origin"],f_start=start["f_start"],f_end=start["f_start"]+2),*refs]))
    return cli(args,"lookup-gb-wram-writer-campaign",[index],address,reason)

def forge(args,source,work,kind):
    bundle=work/kind/Path(source["bundle_path"]).name
    copy_recording(source["bundle_path"],bundle)
    manifest=bundle/"manifest.json";m=json.loads(manifest.read_bytes())
    member=next(i for i in m["members"] if i["role"]=="events")
    file=bundle/member["path"];events=[json.loads(l) for l in file.read_bytes().splitlines()]
    altered=False
    for e in events:
        p=e["payload"]
        if e["class"]==CLASSES[1] and not altered:
            b=bytearray.fromhex(p["data"])
            for pos in range(0,len(b),32):
                if b[pos+30]==1 and int.from_bytes(b[pos+26:pos+28],"little")==0xe100:
                    if kind=="omit": del b[pos:pos+32];p["rows"]-=1
                    else: b[pos+30]=2
                    p["data"]=b.hex();altered=True;break
    assert altered
    data=b"".join(json.dumps(e,separators=(",",":")).encode()+b"\n" for e in events)
    file.write_bytes(data);member["bytes"]=m["counters"]["bytes"]=len(data)
    member["sha256"]=hashlib.sha256(data).hexdigest()
    raw=json.dumps(m,separators=(",",":")).encode();manifest.write_bytes(raw)
    return lookup(args,dict(bundle_path=str(bundle),manifest_sha256=hashlib.sha256(raw).hexdigest()),reason="GB WRAM native sequence" if kind=="omit" else "native row digest")

def run(args,model,out):
    rom=cartridge(args.header,model,out)
    state=out/"split"/"inherited.mst"
    proofs={}
    for phase in ("split","restored","whole"):
        case=out/phase;case.mkdir()
        env=dict(os.environ,EMUCAP_PORT=str(free_port()),EMUCAP_REPO_ROOT=str(args.repo),EMUCAP_EMU_HOME=str(case/"home"))
        env.pop("MESEN_BIN",None)
        if args.native:env["MESEN_BIN"]=str(args.native.resolve())
        w=Witness(case,env,args.bin/"emucap-mcp");launch=None
        try:
            w.process.initialize();w.call("bootstrap");launch=w.launch_frozen(model,rom);status=w.call("status")
            assert set(CLASSES)<={c["id"] for c in status["recording_capability"]["event_classes"]},status["recording_capability"]["revision"]
            def record(origin="next_frame_boundary",frames=1,*,w=w,case=case):
                return ref(w.call("debug",dict(operation="record_window",known_capability_revision=w.call("status")["capability_revision"],arguments=dict(origin=origin,frames=frames,output_root=str(case),event_classes=CLASSES))))
            if phase=="restored":
                w.call("load_state",dict(path=stage_save(case,state)));w.call("resume")
                proof=lookup(args,record())
                assert proof["unknown"]>0 and proof["known"]==0,proof
                proofs[phase]=proof;continue
            cold=lookup(args,record("launch_first_instruction"))
            assert cold["opening"]["cpu"]==0,cold["opening"]
            w.call("set_breakpoint",dict(kind="exec",memory_type="gameboyMemory",start=0x30e,end=0x30e,pause_on_hit=True))
            w.call("step",dict(unit="frames",count=500))
            assert any(e.get("pc")==0x30e for e in w.call("poll_events")["events"])
            w.call("clear_all_breakpoints");w.call("resume");record()
            w.call("write_memory",dict(memory_type="gbHighRam",address=0,hex="01"))
            if phase=="whole":
                single=lookup(args,record(frames=2))
                split=proofs["split"]["joined"]
                def relative(p):
                    opening=p["opening"]
                    def fetch(f):
                        return (f["ordinal"]-opening["cpu"],f["tick"]-opening["master"],f["pc"],f["bus_address"],f["opcode"])
                    return {
                        "counts": [p["closing"][k]-opening[k] for k in ("cpu","writes","master")],
                        "hits":[(fetch(r["fetch"]), r["offset"], fetch(r["last_write"]["dispatch"]),
                            r["last_write"]["address"],r["last_write"]["sequence"]-opening["cpu"]-opening["writes"],
                            r["last_write"]["tick"]-opening["master"],r["last_write"]["value"])
                            for r in p["matches"]],
                    }
                assert relative(single)==relative(split),(relative(single),relative(split))
                proofs[phase]=dict(absolute_opening=single["opening"],relative=relative(single))
                continue
            first=record();second=record();refs=[first,second]
            a,b,joined=lookup(args,first),lookup(args,second),chain(args,refs,out)
            assert a["closing"]==b["opening"],(a,b)
            hits=[r["last_write"] for r in a["matches"]]
            assert [w["dispatch"]["pc"] for w in hits[:2]]==[0x156,0x163] and hits[0]["value"]==hits[1]["value"]==0x3c,hits
            assert b["unknown"]>0 and b["known"]==0 and joined["known"]==a["known"]+b["unknown"] and joined["unknown"]==0
            if model=="gbc":
                banks=lookup(args,first,0xd100)["matches"]
                assert [(r["offset"],r["fetch"]["opcode"]) for r in banks]==[(0x2100,4),(0x3100,12),(0x2100,4)],banks
            proofs[phase]=dict(first=a,second=b,joined=joined,negative={s:forge(args,first,out,s) for s in ["actor","omit"]},cold=cold["opening"])
            w.call("write_memory",dict(memory_type="gbHighRam",address=0,hex="01"))
            third=record()
            proofs[phase]["negative"]["host_edit"]=chain(args,[second,third],out,reason="native frame seam")
            w.call("set_breakpoint",dict(kind="exec",memory_type="gameboyMemory",start=0xc100,end=0xc100,pause_on_hit=True))
            w.call("step",dict(unit="frames",count=4))
            assert any(e.get("pc")==0xc100 for e in w.call("poll_events")["events"])
            w.call("clear_all_breakpoints")
            w.call("save_state",dict(path=str(state)))
        finally:
            try:
                if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
            finally:w.process.close()
    return proofs
if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--header",required=True,type=Path);p.add_argument("--native",type=Path)
    p.add_argument("--repo",type=Path,default=ROOT);p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--system",choices=("gb","gbc"),required=True);p.add_argument("--output",type=Path,required=True)
    args=p.parse_args();args.output.mkdir(parents=True,exist_ok=False)
    print(json.dumps(run(args,args.system,args.output),indent=2))
