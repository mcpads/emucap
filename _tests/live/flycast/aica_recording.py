#!/usr/bin/env python3
"""Verify real sound-CPU fetches against an independent native counter and guest memory."""
import argparse
import copy
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

from aica_trace import ARM, GATE, program
from instruction_clock import ROOT, Witness, free_port, write_elf

ROW = "dreamcast_aica_arm7_instruction"
TRANSFER="dreamcast_aica_sh4_upload"
SPECIAL="dreamcast_aica_upload_fence"
CLASSES = ["frame_boundary", ROW, ROW + "_fence", "frame_completed"]


def run(args, tmp):
    media = args.content or tmp/"driver.elf"
    if not args.content:
        write_elf(media, program())
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()))
    for var in ["FLYCAST_APP", "EMUCAP_EMU_HOME", "EMUCAP_FLYCAST_BUILD_HOME"]:
        env.pop(var, None)
    if args.native:
        env["FLYCAST_APP"] = str(args.native.resolve())
    w = Witness(tmp, env, args.bin/"emucap-mcp")
    sid = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        sid = w.launch_frozen("dc", media, freeze_after_attach=True, execution_profile="flycast_aica_repeatable" if args.fixed else "flycast_aica_interpreter")
        status=w.call("status")
        rev=status["capability_revision"]
        cap=status["recording_capability"]
        assert {v["id"] for v in cap["event_classes"]}>=set(CLASSES+[TRANSFER,SPECIAL]) and cap["origins"]==["next_frame_boundary"],cap
        if args.fixed:
            assert cap["repeatability"]["profile"]=="flycast_aica_repeatable",cap
        def debug(op,params):
            return w.call("debug",dict(operation=op,arguments=params,known_capability_revision=rev))
        while status["frame"]<args.field:
            n=min(args.field-status["frame"],status["execution_limits"]["max_sync_advance_count"])
            assert w.call("step",dict(unit="frames",count=n))["status"]=="completed"
            status=w.call("status")
        selected=CLASSES if args.arm_only else ["frame_boundary",ROW,TRANSFER,SPECIAL,"frame_completed"]
        if args.wave_dma:
            assert args.content and not args.arm_only
            selected=["frame_boundary",ROW,TRANSFER,"dreamcast_aica_wave_dma","dreamcast_aica_wave_dma_fence","frame_completed"]
        refs=[]
        def record(frames, loss=False):
            dest=tmp/"bundles"
            dest.mkdir(exist_ok=True)
            before=debug("aica_trace",dict(action="position"))
            params=dict(origin="next_frame_boundary",frames=frames,event_classes=selected,
                      output_root=str(dest),limits=dict(max_host_ms=120000))
            if args.fixed:params["require_repeatable"]=True
            if loss:params["limits"]["max_events"]=4
            ref=debug("record_window",params)
            if loss:
                assert ref["integrity"]!="complete" and ref["dropped"]>0,ref
                check=subprocess.run([args.bin/"emucap","verify-instruction-trace",ref["bundle_path"],
                                    "--manifest-sha256",ref["manifest_sha256"]],capture_output=True)
                assert check.returncode,check
                manifest=json.loads((Path(ref["bundle_path"])/"manifest.json").read_text())
                return {k:manifest["terminal"].get(k,ref.get(k)) for k in ("integrity","dropped","reason")}
            refs.append({k:ref[k] for k in ("bundle_path","manifest_sha256")})
            assert ref["integrity"]=="complete",ref
            after=debug("aica_trace",dict(action="position"))
            got=json.loads(subprocess.check_output([args.bin/"emucap","verify-instruction-trace",ref["bundle_path"],
                             "--manifest-sha256",ref["manifest_sha256"]]))
            assert got["instruction_records"]==after["ordinal"]-before["ordinal"]
            rows=0
            refused=0
            sample={}
            last_store=None
            uploads=[]
            fetched=set()
            normalized=hashlib.sha256()
            for member in sorted((Path(ref["bundle_path"])/"events").glob("*.ndjson")):
                with member.open() as stream:
                    for e in map(json.loads,stream):
                        if e["class"]==TRANSFER:
                            uploads.append(e)
                        if e["class"]!=ROW:continue
                        p=e["payload"]
                        assert p["ordinal"]==before["ordinal"]+rows
                        if not args.content:
                            for u in uploads:
                                q=u["payload"]
                                if (q["offset"]==p["pc"] and q["stored"]==q["data"]==p["opcode"] and
                                    q["next_arm_ordinal"]<=p["ordinal"] and u["clock"]["tick"]<=e["clock"]["tick"]):
                                    fetched.add(p["pc"])
                            index=rows if rows<2 else 2+(rows-2)%5
                            assert p["pc"]==index*4 and p["opcode"]==ARM[index]
                            if index==5:
                                last_store=int.from_bytes(bytes.fromhex(p["gpr_le"])[4:8],"little")
                        if len(sample)<16:sample.setdefault(p["pc"],p["opcode"])
                        refused+=not p["condition_passed"]
                        normalized.update(json.dumps([e["clock"]["tick"]-before["tick"],{k:v for k,v in p.items() if k not in ("ordinal","epoch")}],sort_keys=True).encode()+b"\n")
                        rows+=1
            for pc,op in sample.items():
                mem=w.call("read_memory",dict(memory_type="aica",address=pc&0x1fffff,length=4))
                assert int.from_bytes(bytes.fromhex(mem["hex"]),"little")==op
            if rows and not args.content and not args.arm_only:
                assert fetched=={4*i for i in range(len(ARM))},fetched
                assert [u["payload"]["offset"] for u in uploads]==[0,4,8,12,16,20,24,256]
            proof=got.get("aica_uploads")
            if args.arm_only:
                assert proof is None
            else:
                assert proof["closing_count"]-proof["opening_count"]==len(uploads),proof
                if rows and not args.content:
                    assert proof["first_fetch_equal"]==len(ARM) and proof["first_fetch_different"]==0,proof
            if last_store is not None:
                value=w.call("read_memory",dict(memory_type="aica",address=256,length=4))
                assert int.from_bytes(bytes.fromhex(value["hex"]),"little")==last_store
            return dict(wave_dma=got.get("aica_wave_dma"),rows=rows,charged=after["tick"]-before["tick"],before=before,after=after,
                        transfers=len(uploads),transfer_proof=proof,paired_pcs=sorted(fetched),guest_sha256=normalized.hexdigest(),failed_conditions=refused,guest_store=last_store,sha256=ref["manifest_sha256"])
        idle=None
        if not args.content:
            idle=record(1)
            assert idle["rows"]==idle["charged"]==0
            refs.clear()
            w.call("write_memory",dict(memory_type="ram",address=GATE,hex="01000000"))
        active=record(1 if args.split else 2)
        forgeries=None
        if not args.content and not args.arm_only and args.split:
            from aica_recording_forgery import verify
            forgeries=verify(args.bin/"emucap",tmp,refs[-1],ROW,TRANSFER,SPECIAL)
        assert active["rows"] and active["failed_conditions"]
        if args.split:
            tail=record(1)
            if not args.content: assert tail["charged"]==tail["rows"]==0
        index=tmp/"campaign.ndjson"
        index.write_text("".join(json.dumps(x)+"\n" for x in [dict(origin="next_frame_boundary",f_start=active["before"]["frame"],f_end=active["before"]["frame"]+2),*refs]))
        receipt=json.loads(subprocess.check_output([args.bin/"emucap","verify-instruction-campaign",index]))
        loss=None
        if args.content and args.loss: loss=record(1,True)
        return dict(campaign=receipt,forgeries=forgeries,loss=loss,server=status["server_build"],host=status["emulator_identity"]["host_build"],idle=idle,active=active)
    finally:
        if sid:
            w.call("stop",dict(launch_id=sid["launch_id"]))
        w.process.close()


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin",type=Path,default=ROOT/"target/release")
    parser.add_argument("--native",type=Path)
    parser.add_argument("--content",type=Path)
    parser.add_argument("--field",type=int,default=32)
    parser.add_argument("--fixed",action="store_true")
    parser.add_argument("--compare",action="store_true")
    parser.add_argument("--arm-only",action="store_true")
    parser.add_argument("--wave-dma",action="store_true")
    parser.add_argument("--loss",action="store_true")
    parser.add_argument("--split",action="store_true")
    parser.add_argument("--output",type=Path,required=True)
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dc-arm7-window-",dir="/tmp") as d:
        tmp=Path(d)
        if args.compare:
            def campaign(split):
                a=copy.copy(args)
                a.split=split
                out=tmp/("split" if split else "whole")
                out.mkdir()
                return run(a,out)
            if args.fixed:
                split=campaign(True)
                time.sleep(2)
                whole=campaign(False)
            else:
                with ThreadPoolExecutor(2) as pool:
                    split,whole=list(pool.map(campaign,[True,False]))
            cmd=[args.bin/"emucap","compare-instruction-campaigns",tmp/"split/campaign.ndjson",tmp/"whole/campaign.ndjson"]
            proof=subprocess.run(cmd,capture_output=True,text=True)
            result=dict(split=split,whole=whole)
            if proof.returncode:
                assert not args.fixed,proof.stderr
                # Ordinary RTC-backed firmware can differ across independent launches.
                fa=split["host"]["firmware_manifest_sha256"]
                fb=whole["host"]["firmware_manifest_sha256"]
                assert fa!=fb and "execution build or content differs" in proof.stderr,proof.stderr
                assert split["active"]["guest_sha256"]==whole["active"]["guest_sha256"]
                result["comparison_refusal"]=proof.stderr.strip()
            else:
                result["comparison"]=json.loads(proof.stdout)
        else:
            result=run(args,tmp)
        args.output.write_text(json.dumps(result,indent=2)+"\n")
