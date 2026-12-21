#!/usr/bin/env python3
"""Hash a complete retail ARM interpreter field and check instruction bytes in AICA RAM."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import tempfile

from instruction_clock import ROOT, Witness, free_port


def campaign(args, tmp):
    env=dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_PORT=str(free_port()),
             EMUCAP_EMU_HOME=str(tmp/"home"),EMUCAP_FLYCAST_AICA_INTERPRETER="1")
    if args.native:
        env["FLYCAST_APP"]=str(args.native)
    else:
        env.pop("EMUCAP_EMU_HOME", None)
        env.pop("FLYCAST_APP",None)
        env.pop("EMUCAP_FLYCAST_BUILD_HOME",None)
    w=Witness(tmp,env,args.bin/"emucap-mcp")
    sid=None
    try:
        w.process.initialize()
        w.call("bootstrap")
        profile=None if args.ordinary else "flycast_aica_interpreter"
        sid=w.launch_frozen("dc",args.content,freeze_after_attach=True,execution_profile=profile)
        status=w.call("status")
        if args.ordinary:
            assert "aica_trace" not in status["methods"]
            return dict(server=status["server_build"],aica_available=False)
        assert "aica_trace" in status["methods"]
        s=w.call("status")
        while s["frame"]<args.field:
            n=min(args.field-s["frame"],s["execution_limits"].get("max_sync_advance_count",8))
            r=w.call("step",dict(unit="frames",count=n))
            assert r["status"]=="completed",r
            s=w.call("status")
        save={"path":str(tmp/"field.state")}
        w.call("save_state",save)

        def window():
            rev=w.call("status")["capability_revision"]
            def trace(action, **values):
                return w.call("debug",dict(operation="aica_trace",known_capability_revision=rev,
                                           arguments=dict(action=action,**values)))
            begin=trace("start",capacity=131072)
            assert w.call("step",dict(unit="frames",count=1))["status"]=="completed"
            end=trace("finish")
            n=end["ordinal"]-begin["ordinal"]
            assert end["complete"] and end["dropped"]==0 and n==end["retained"]>0,end
            h=hashlib.sha256()
            sample={}
            previous=None
            skipped=0
            for i in range(0,n,128):
                page=trace("read",epoch=begin["epoch"],first_ordinal=begin["ordinal"],offset=i,count=min(128,n-i))
                for j,r in enumerate(page["rows"]):
                    assert r["ordinal"]==begin["ordinal"]+i+j and r["r"][15]==(r["pc"]+8)&0xffffffff
                    assert r["tick"]>=begin["tick"] and (previous is None or previous<r["tick"])
                    previous=r["tick"]
                    if len(sample)<16:
                        sample.setdefault(r["pc"],r["opcode"])
                    skipped+=not r["condition_passed"]
                    h.update(json.dumps({**r,"ordinal":i+j,"tick":r["tick"]-begin["tick"],
                                         "arm_reset":r["arm_reset"]-begin["arm_resets"]},
                                        sort_keys=True,separators=(",",":")).encode()+b"\n")
            assert previous<end["tick"]
            for pc,op in sample.items():
                mem=w.call("read_memory",dict(memory_type="aica",address=pc&0x1fffff,length=4))
                assert int.from_bytes(bytes.fromhex(mem["hex"]),"little")==op,(pc,op,mem)
            return dict(begin=begin,end=end,rows=n,sample=sample,condition_failed=skipped,digest=h.hexdigest())
        a=window()
        w.call("load_state",save)
        b=window()
        assert a["digest"]==b["digest"] and a["rows"]==b["rows"] and a["begin"]["epoch"]!=b["begin"]["epoch"]
        return dict(server=status["server_build"],host=status["emulator_identity"]["host_build"],first=a,restored=b)
    finally:
        if sid and sid.get("launch_id"):
            w.call("stop",dict(launch_id=sid["launch_id"]))
        w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native",type=Path)
    p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--content",type=Path,required=True)
    p.add_argument("--field",type=int,default=400)
    p.add_argument("--ordinary",action="store_true")
    p.add_argument("--output",type=Path,required=True)
    args=p.parse_args()
    with tempfile.TemporaryDirectory(prefix="aica-retail-",dir="/tmp") as tmp:
        args.output.write_text(json.dumps(campaign(args,Path(tmp)),indent=2)+"\n")
