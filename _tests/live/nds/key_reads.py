#!/usr/bin/env python3
"""Check game-observed DS keypad replay against joint dispatch and VBlank receipts."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import struct
import subprocess

from processor_clock import Witness, ROOT, free_port
from recording_copy import copy_recording

native=importlib.import_module("key-reads")
CPU="nds_scheduler_instruction"
READ="nds_key_read_with_cpu"
FENCE="nds_key_read_fence"
CLASSES=["frame_boundary",CPU,CPU+"_fence",READ,FENCE,"frame_completed"]


def reject_mutations(cli, out, ref):
    cases = [
        ("wrong-owner", READ, "local_ordinal", "preceding CPU dispatch"),
        ("wrong-clock", READ, "cpu_tick", "preceding CPU dispatch"),
        ("wrong-mask", READ, "replay_mask", "protected bits"),
        ("wrong-sequence", READ, "sequence", "preceding CPU dispatch"),
        ("wrong-counter", FENCE, "native_count", "closing counter"),
    ]
    for name, event, field, reason in cases:
        bundle = out/name/Path(ref["bundle_path"]).name
        copy_recording(ref["bundle_path"], bundle)
        manifest = json.loads((bundle/"manifest.json").read_bytes())
        member = next(m for m in manifest["members"] if m["role"]=="events")
        path = bundle/member["path"]
        rows = [json.loads(line) for line in path.read_bytes().splitlines()]
        row=next(r for r in rows if r["class"]==event and (event!=FENCE or r["payload"]["closing"]))
        row["payload"][field] ^= 1
        data="".join(json.dumps(r,separators=(",",":"))+"\n" for r in rows).encode()
        path.write_bytes(data)
        member.update(bytes=len(data),sha256=hashlib.sha256(data).hexdigest())
        raw=json.dumps(manifest,separators=(",",":")).encode()
        (bundle/"manifest.json").write_bytes(raw)
        result=subprocess.run([cli,"verify-controller-polls",bundle,"--manifest-sha256",hashlib.sha256(raw).hexdigest()],capture_output=True,text=True)
        assert result.returncode and reason in result.stderr,(name,result.stderr)


def run(args):
    out=args.output.resolve()
    out.mkdir(parents=True,exist_ok=False)
    game=out/"reads.nds"
    native.fixture.cartridge(game,[native.guest(0),native.guest(1)])
    env=dict(os.environ,EMUCAP_PORT=str(free_port()),EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_EMU_HOME=str(out/"home"))
    env.pop("EMUCAP_DESMUME_BIN",None)
    if args.binary:
        env["EMUCAP_DESMUME_BIN"]=str(args.binary.resolve())
    w=Witness(out,env)
    proc=w.process;proc.initialize()
    launched=None
    cli=ROOT/"target/release/emucap"
    try:
        w.call("bootstrap")
        launched=w.call("launch",dict(system="nds",content_path=str(game),sound=False,display=False))
        status=w.call("status")
        if status["state"]!="frozen":w.call("pause")
        assert {READ,FENCE}.issubset({c["id"] for c in status["recording_capability"]["event_classes"]})
        def debug(method,**params):
            return w.call("debug",dict(operation=method,arguments=params,known_capability_revision=w.call("status")["capability_revision"]))
        def step(): assert w.call("step",dict(unit="frames",count=1))["status"]=="completed"
        def capture():
            return debug("record_window",origin="next_frame_boundary",frames=1,event_classes=CLASSES,output_root=str(out))
        def verify(ref,*extra):
            return json.loads(subprocess.check_output([cli,"verify-controller-polls",ref["bundle_path"],"--manifest-sha256",ref["manifest_sha256"],*extra]))
        def ram(rows):
            for cpu in (0,1):
                name=("arm9","arm7")[cpu]
                data=w.call("read_memory",dict(memory_type=name,address=native.RAM[cpu],length=32))
                words=struct.unpack("<8I",bytes.fromhex(data["hex"]))
                lane=[r["controller_word"] for r in rows if r["cpu_id"]==cpu]
                assert len(lane)==(4,8)[cpu] and list(words[:len(lane)])==lane
        step()
        state=out/"start.state"
        w.call("save_state",dict(path=str(state)))
        plan=[]
        summary=[]
        for trial in range(3):
            if trial:
                w.call("load_state",dict(path=str(state)))
            step()
            cursor=debug("read_input_polls",limit=1)
            if plan:
                result=debug("queue_input_poll_replay",generation=cursor["generation"],clock_epoch=cursor["clock_epoch"],after_sequence=cursor["last_sequence"],entries=plan)
                assert result["queued"]==len(plan)
            ref=capture()
            if trial==2:
                assert ref.get("integrity")!="complete" and ref["execution_outcome"]=="loss_detected",ref
                assert ref["dropped"]>0 and ref["cleanup"]["transient_input"]=="released",ref
                invalid=subprocess.run([cli,"verify-controller-polls",ref["bundle_path"],"--manifest-sha256",ref["manifest_sha256"]],capture_output=True)
                assert invalid.returncode
                summary.append({"mismatch":ref})
                break
            assert ref["integrity"]=="complete",ref
            if plan:
                (out/"plan.json").write_text(json.dumps(plan))
            receipt=verify(ref,*(["--expected-replay",out/"plan.json"] if plan else []))
            assert receipt["polls"]==12 and receipt["replayed"]==12*trial
            rows=debug("read_input_polls",after_sequence=cursor["last_sequence"])["entries"]
            assert len(rows)==12
            ram(rows)
            if trial==1:
                reject_mutations(cli,out,ref)
            summary.append(dict(bundle=ref,receipt=receipt))
            plan=[dict(selector=r["selector"],controller_word=r["native_word"]^r["replay_mask"]) for r in rows]
            if trial:
                plan[0]["selector"]^=1<<8
        (out/"summary.json").write_text(json.dumps(summary,indent=2)+"\n")
    finally:
        if launched:w.call("stop",dict(launch_id=launched["launch_id"]))
        proc.close()


def compare_partitions(args):
    out=args.output.resolve()
    game=out/"reads.nds"
    indices=[]
    for name,parts in (("split",(1,1)),("continuous",(2,))):
        directory=out/name
        directory.mkdir()
        env=dict(os.environ,EMUCAP_PORT=str(free_port()),EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_EMU_HOME=str(directory/"home"))
        env.pop("EMUCAP_DESMUME_BIN",None)
        if args.binary:env["EMUCAP_DESMUME_BIN"]=str(args.binary.resolve())
        w=Witness(directory,env)
        launch=None
        try:
            w.process.initialize()
            w.call("bootstrap")
            launch=w.call("launch",dict(system="nds",content_path=str(game),sound=False,display=False))
            if w.call("status")["state"]!="frozen":w.call("pause")
            w.call("step",dict(unit="frames",count=2))
            revision=w.call("status")["capability_revision"]
            refs=[]
            for n in parts:
                r=w.call("debug",dict(operation="record_window",known_capability_revision=revision,
                    arguments=dict(origin="next_frame_boundary",frames=n,event_classes=CLASSES,output_root=str(directory))))
                assert r["integrity"]=="complete"
                refs.append({k:r[k] for k in ("bundle_path","manifest_sha256")})
            index=directory/"campaign.jsonl"
            index.write_text("".join(json.dumps(r)+"\n" for r in [dict(origin="next_frame_boundary",f_start=2,f_end=4),*refs]))
            indices.append(index)
        finally:
            if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
            w.process.close()
    result=subprocess.check_output([ROOT/"target/release/emucap","compare-instruction-campaigns",*indices])
    comp=json.loads(result)
    assert comp["first"]["controller_polls"]["polls"]==24 and comp["first"]["windows"]==2 and comp["second"]["windows"]==1
    (out/"comparison.json").write_bytes(result)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path)
    parser.add_argument("--output",type=Path,required=True)
    args=parser.parse_args()
    run(args)
    compare_partitions(args)
