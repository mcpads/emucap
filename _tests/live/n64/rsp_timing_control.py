#!/usr/bin/env python3
"""Verify a portable SP timing ROM's task signatures and counts on managed cxd4."""
import argparse
import json
import os
import tempfile
from pathlib import Path
import struct

from dispatch_recording import ROOT, Witness, free_port
from rsp_timing_probe import build, CASES, decode, ENTRY, guest_layout, REPEATS, REPORT, SIZE


def trial_span(before, after, expected, epoch):
    """Check one guest measurement call against two independently parked plugin counters."""
    if not (
        before["clock_domain"] == after["clock_domain"] == "mupen64plus.cxd4_dispatch_order"
        and before["epoch"] == after["epoch"] == epoch
        and after["next_ordinal"] - before["next_ordinal"] == expected
        and after["lle_tasks"] - before["lle_tasks"] == int(expected != 0)
        and before["gfx_tasks_bypassed"] == after["gfx_tasks_bypassed"]
        and before["audio_tasks_bypassed"] == after["audio_tasks_bypassed"]
    ):
        raise ValueError("RSP trial counters differ")
    return {
        "start": before["next_ordinal"], "end": after["next_ordinal"],
        "start_lle_tasks": before["lle_tasks"], "end_lle_tasks": after["lle_tasks"],
    }


def run(repo, binaries, template, work, observe_trials):
    rom = work/"probe.z64"
    digest = build(template,rom)
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(repo), EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(work/"home"))
    for k in ("EMUCAP_M64P_ROOT","EMUCAP_M64P_BIN","EMUCAP_N64_RSP_LLE","EMUCAP_N64_TRACE_VI"):
        env.pop(k,None)
    w = Witness(work,env,binaries/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch=w.launch_frozen("n64",rom,execution_profile="rsp_lle_repeatable")
        def stop_at(pc):
            bp=w.call("set_breakpoint",dict(kind="exec",memory_type="cpu",start=pc,end=pc,pause_on_hit=True))
            for _ in range(32):
                step,failed=w.call_result("step",dict(count=1,unit="vertical_interrupts"))
                if failed:
                    raise RuntimeError((step,w.call_result("get_state")))
                if step.get("reason")=="breakpoint":
                    break
            state=w.call("get_state")
            assert state["state"]["pc"]==pc,state
            w.call("clear_breakpoint",dict(id=bp["id"]))
            return state["rsp_position"]
        first=stop_at(ENTRY)
        _, stop_pc, sites = guest_layout()
        positions = [stop_at(pc) for pc in sites] if observe_trials else []
        last=stop_at(stop_pc)
        data=b"".join(bytes.fromhex(w.call("read_memory",dict(memory_type="rdram",address=REPORT+i,length=min(256,SIZE-i)))["hex"])
                      for i in range(0,SIZE,256))
        report=decode(data)
        # Recompute no timing quantity from RSP instruction counts. Test that
        # stale/incomplete captures and a wrong microcode signature fail independently.
        rejected=[]
        for label,word in [("uncommitted",0),("case_trial",4),("elapsed",6),("polls",7),("halt",8),("signature",9)]:
            modified=bytearray(data)
            value={0:0,4:1,6:struct.unpack_from(">I",data,20)[0],7:0,8:0,9:1}[word]
            struct.pack_into(">I",modified,word*4,value)
            try:
                decode(modified)
            except ValueError:
                rejected.append(label)
            else:
                raise AssertionError(f"accepted {label}")
        assert first["epoch"]==last["epoch"]
        assert last["next_ordinal"]-first["next_ordinal"]==REPEATS*sum(len(code) for _,code,_ in CASES)
        assert last["lle_tasks"]-first["lle_tasks"]==REPEATS*sum(bool(code) for _,code,_ in CASES)
        if observe_trials:
            positions.append(last)
            for index, (name, code, _) in enumerate(CASES):
                for trial, sample in enumerate(report["cases"][name]["trials"]):
                    i = index * REPEATS + trial
                    a, b = positions[i:i+2]
                    span = trial_span(a,b,len(code),first["epoch"])
                    span["opening_r4300_pc"] = sites[i]
                    span["closing_r4300_pc"] = sites[i+1] if i+1 < len(sites) else stop_pc
                    sample["native_rsp"] = span
            # Moving an interior boundary changes two trials while preserving total counts.
            moved = dict(positions[1], next_ordinal=positions[1]["next_ordinal"]+1)
            for key, changed in (("ordinal", moved),
                ("clock_epoch", dict(positions[1],epoch=first["epoch"]+1)),
                ("forwarded_audio", dict(positions[1],audio_tasks_bypassed=first["audio_tasks_bypassed"]+1)),
                ("forwarded_gfx", dict(positions[1],gfx_tasks_bypassed=first["gfx_tasks_bypassed"]+1)),
                ("task_count", dict(positions[1],lle_tasks=first["lle_tasks"]+1))):
                try:
                    trial_span(positions[0],changed,0,first["epoch"])
                except ValueError:
                    rejected.append("trial_" + key)
                else:
                    raise AssertionError(f"accepted altered RSP trial {key}")
        status=w.call("status")
        return dict(report=report,rejected=rejected,control="cxd4 functional interpreter",rom_sha256=digest,
                    server=status["server_build"],host=status["emulator_identity"]["host_build"],opening=first,closing=last)
    finally:
        if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo",type=Path,default=ROOT)
    p.add_argument("--bin",type=Path)
    p.add_argument("--template",type=Path,required=True)
    p.add_argument("--output",type=Path,required=True)
    a=p.parse_args()
    with tempfile.TemporaryDirectory(prefix="n64-rsp-timing-") as folder:
        root = Path(folder)
        bins = a.bin or a.repo/"target/release"
        baseline = root/"baseline"
        baseline.mkdir()
        reference = run(a.repo,bins,a.template,baseline,False)
        observed = root/"observed"
        observed.mkdir()
        r = run(a.repo,bins,a.template,observed,True)
        assert reference["rom_sha256"] == r["rom_sha256"] and reference["host"] == r["host"]
        for name in reference["report"]["cases"]:
            for original, measured in zip(reference["report"]["cases"][name]["trials"],r["report"]["cases"][name]["trials"],strict=True):
                assert original == {k:v for k,v in measured.items() if k != "native_rsp"}, (name,original,measured)
        r["uninterrupted_reference"] = "All 40 guest trial rows equal the independent run with no intra-probe debugger stops."

    a.output.write_text(json.dumps(r,indent=2)+"\n")
