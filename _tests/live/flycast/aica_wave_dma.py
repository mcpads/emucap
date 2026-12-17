#!/usr/bin/env python3
"""A real SH4 G2 DMA uploads an ARM driver, optionally replaced by a later direct store."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from aica_trace import ARM, GATE
from aica_recording import ROW, TRANSFER
from instruction_clock import ROOT, Witness, free_port, write_elf

DMA="dreamcast_aica_wave_dma"
FENCE=DMA+"_fence"
CLASSES=["frame_boundary",ROW,TRANSFER,DMA,FENCE,"frame_completed"]
SOURCE=0x0c030000


def driver(overwrite, length, delay=0):
    ins=[]
    refs=[]
    def literal(reg, value):
        refs.append((len(ins),reg,value))
        ins.append(0)
    def wait_nonzero(reg):
        ins.extend([0x6002|reg<<4,0x2008,0x89fc])
    literal(1,0xa0702c00)
    ins.extend([0xe001,0x2100])
    literal(2,0x8c000000+GATE)
    ins.extend([0xe000,0x2202])
    wait_nonzero(2)
    literal(2,SOURCE|0xa0000000)
    ins.extend([0xe000,0xe500|length//4,0x2202,0x7204,0x4510,0x8bfb])
    literal(2,SOURCE|0xa0000000)
    for word in ARM:
        literal(4,word)
        ins.extend([0x2242,0x7204])
    literal(6,0xa05f6900)
    literal(4,0x8000)
    ins.append(0x2642)  # clear earlier SPU-DMA status
    literal(2,0x8c000000+GATE+20)
    ins.extend([0x6062,0x2202])  # guest records the cleared status before issuing ADST
    literal(6,0xa05f7800)
    for index,val in [(0,0x00800000),(1,SOURCE),(2,length),(3,0),(4,0),(5,1),(6,1)]:
        literal(4,val)
        ins.append(0x1640|index)
    ins.extend([0x5066,0xc801,0x8bfc])  # wait for actual ADST to clear
    literal(5,0xa05f6900)
    literal(2,0x8c000000+GATE+16)
    ins.extend([0x6052,0x2202])  # retain Holly ISTNRM for independent readback
    if delay:
        literal(5,delay)
        ins.extend([0x4510,0x8bfd])  # DT R5; BF back to DT
    if overwrite:
        literal(2,0xa0800004)
        literal(4,0xe3a0100a)
        ins.append(0x2242)
    literal(3,0xa0800100)
    ins.extend([0xe000,0x2302,0x2100])
    wait_nonzero(3)
    ins.extend([0xe001,0x2100,0xaffe,0x0009])
    if len(ins)%2:ins.append(0x0009)
    pool=[]
    for at,reg,val in refs:
        offset=(len(ins)*2+len(pool)*4-((at*2+4)&~3))//4
        assert 0<=offset<=255
        ins[at]=0xd000 | reg<<8 | offset
        pool.append(val)
    return struct.pack(f"<{len(ins)}H{len(pool)}I",*ins,*pool)


def capture(a, temp, overwrite, length, partition=1, delay=0):
    temp.mkdir()
    media=temp/"driver.elf"
    write_elf(media,driver(overwrite,length,delay))
    env=dict(os.environ,EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_PORT=str(free_port()))
    for k in ["FLYCAST_APP","EMUCAP_FLYCAST_BUILD_HOME","EMUCAP_EMU_HOME"]:env.pop(k,None)
    if a.native:env["FLYCAST_APP"]=str(a.native.resolve())
    w=Witness(temp,env,a.bin/"emucap-mcp")
    launch=None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch=w.launch_frozen("dc",media,execution_profile="flycast_aica_repeatable" if delay else "flycast_aica_interpreter",freeze_after_attach=True)
        st=w.call("status")
        while st["frame"]<32:
            w.call("step",dict(unit="frames",count=min(32-st["frame"],8)))
            st=w.call("status")
        def capture_window(frames=1):
            dest=temp/"bundles"
            dest.mkdir(exist_ok=True)
            ref=w.call("debug",dict(operation="record_window",known_capability_revision=st["capability_revision"],
                arguments=dict(origin="next_frame_boundary",frames=frames,event_classes=CLASSES,output_root=str(dest),limits={"max_host_ms":120000})))
            assert ref["integrity"]=="complete" and ref["dropped"]==0,ref
            proof=json.loads(subprocess.check_output([a.bin/"emucap","verify-instruction-trace",ref["bundle_path"],
                                                      "--manifest-sha256",ref["manifest_sha256"]]))
            lines=[]
            for chunk in sorted((Path(ref["bundle_path"])/"events").glob("*.ndjson")):
                lines.extend(json.loads(x) for x in chunk.read_bytes().splitlines())
            return ref,proof,lines
        _,idle,_=capture_window()
        assert idle["instruction_records"]==idle["aica_wave_dma"]["bytes_copied"]==0
        w.call("write_memory",dict(memory_type="ram",address=GATE,hex="01000000"))
        ref,proof,events=capture_window(partition)
        windows=[proof]
        refs=[{k:ref[k] for k in ("bundle_path","manifest_sha256")}]
        if partition==1:
            tail,eof,tail_events=capture_window()
            windows.append(eof)
            if delay:
                assert proof["instruction_records"]==0 and eof["instruction_records"]>0,(proof,eof)
                assert proof["aica_wave_dma"]["bytes_copied"]==length and eof["aica_wave_dma"]["bytes_copied"]==0
                assert eof["aica_wave_dma"]["first_fetch_equal"]==0
                events+=tail_events
            else:
                assert eof["instruction_records"]==0 and eof["aica_wave_dma"]["bytes_copied"]==0
            refs.append({k:tail[k] for k in ("bundle_path","manifest_sha256")})
        index=temp/"campaign.jsonl"
        index.write_text("".join(json.dumps(v)+"\n" for v in [dict(origin="next_frame_boundary",f_start=proof["f_start"],f_end=proof["f_start"]+2),*refs]))
        archive=json.loads(subprocess.check_output([a.bin/"emucap","verify-instruction-campaign",index]))
        assert archive["aica_dma"]["bytes_copied"]==length
        d=archive["aica_dma"]
        assert d["bytes_copied"]==length and d["end_transfer"]-d["first_transfer"]==1,d
        rows=[e["payload"] for e in events if e["class"]==DMA]
        assert all(p["source"]==SOURCE and p["destination"]==0x00800000 and p["length"]==length for p in rows),rows
        data=b"".join(bytes.fromhex(p["data_le"]) for p in rows)
        assert data==struct.pack("<7I",*ARM)+bytes(length-28)
        done=rows[-1]
        assert done["completed"] and done["istnrm"]&0x8000 and done["adst"]==0 and done["adsusp"]&16
        assert done["scheduler_tick"]>=rows[0]["scheduler_tick"]
        sources=[p for p in rows if not p["completed"]]
        assert len(sources)==(length+255)//256
        sh4=[e["payload"] for e in events if e["class"]==TRANSFER]
        # Reset-release guest clears word at 0x100; this is inside only the long transfer.
        assert d["words_overwritten_by_sh4"]==int(overwrite)+int(length>256),d
        assert d["first_fetch_equal"]==7-int(overwrite) and d["first_fetch_different"]==0,d
        regs=[e["payload"] for e in events if e["class"]==ROW]
        assert regs and regs[1]["opcode"]==(0xe3a0100a if overwrite else ARM[1])
        stores=[int.from_bytes(bytes.fromhex(p["gpr_le"])[4:8],"little") for p in regs if p["pc"]==20]
        def word(region,addr):
            v=w.call("read_memory",dict(memory_type=region,address=addr,length=4))
            return int.from_bytes(bytes.fromhex(v["hex"]),"little")
        assert word("aica",256)==stores[-1] and word("ram",GATE+16)&0x8000
        assert not word("ram",GATE+20)&0x8000
        assert (done["scheduler_tick"]>sources[0]["scheduler_tick"])==(length>128)
        negatives=None
        if overwrite and partition==1 and not delay:
            from aica_wave_forgery import verify
            negatives=verify(a.bin/"emucap",temp,ref,DMA,FENCE)
        return dict(windows=[dict(start=v["f_start"],end=v["f_end"],instructions=v["instruction_records"],dma=v["aica_wave_dma"]) for v in windows],campaign=archive,negatives=negatives,server=st["server_build"],host=st["emulator_identity"]["host_build"],proof=d,manifest=ref["manifest_sha256"],
                    dispatches=len(regs),source_sha256=hashlib.sha256(data).hexdigest(),returned=stores[-1],sh4_writes=len(sh4),
                    scheduler_copy=sources[0]["scheduler_tick"],scheduler_completion=done["scheduler_tick"],
                    completion_status=done["istnrm"],dispatch_overwrite=regs[1]["opcode"])
    finally:
        if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--native",type=Path)
    p.add_argument("--output",type=Path,required=True)
    p.add_argument("--seam", type=int, help="SH4 loop iterations separating copy and release by one VI field")
    a=p.parse_args()
    with tempfile.TemporaryDirectory(prefix="dc-wave-dma-",dir="/tmp") as tmp:
        results={}
        if a.seam:
            for overwrite in (False,True):
                locations=[]
                partitions=[]
                for n in (1,2):
                    folder=Path(tmp)/f"{overwrite}-{n}"
                    result=capture(a,folder,overwrite,288,n,a.seam)
                    assert result["campaign"]["aica_uploads"]["first_fetch_equal"]==int(overwrite)
                    locations.append(folder/"campaign.jsonl")
                    partitions.append(result["windows"])
                comparison=json.loads(subprocess.check_output([a.bin/"emucap","compare-instruction-campaigns",*locations]))
                results["overwrite" if overwrite else "copy"]=dict(campaign=result["campaign"],partitions=partitions,dispatch_sha256=comparison["dispatch_sha256"])
            a.output.write_text(json.dumps(results,indent=2)+"\n")
            raise SystemExit(0)
        for tag,overwrite,length in [("short",False,32),("long",False,288),("overwrite",True,288)]:
            results[tag]=capture(a,Path(tmp)/tag,overwrite,length)
        with ThreadPoolExecutor(2) as pool:
            p0=pool.submit(capture,a,Path(tmp)/"split",True,288,1)
            p1=pool.submit(capture,a,Path(tmp)/"whole",True,288,2)
            starts=[p0.result(),p1.result()]
        cmp=subprocess.run([a.bin/"emucap","compare-instruction-campaigns",Path(tmp)/"split/campaign.jsonl",Path(tmp)/"whole/campaign.jsonl"],capture_output=True,text=True)
        if cmp.returncode:
            assert starts[0]["host"]["firmware_manifest_sha256"]!=starts[1]["host"]["firmware_manifest_sha256"] and "execution build or content differs" in cmp.stderr
            results["independent"]=dict(refusal=cmp.stderr.strip(),campaigns=[s["campaign"] for s in starts])
        else:
            results["independent"]=json.loads(cmp.stdout)
        a.output.write_text(json.dumps(results,indent=2)+"\n")
