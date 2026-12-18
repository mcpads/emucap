"""Resolve native last writers via the managed debug operation in two independent launches."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import sys
import tempfile

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from support import default_binary, staged_core
cartridge = importlib.import_module("gb-wram-writer").cartridge

def run(args, system, out):
    rom=cartridge(args.header,system,out)
    save=out/"guest.mst"
    result={}
    for phase in ("origin","restore"):
        case=out/phase
        case.mkdir()
        env=dict(os.environ,EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_PORT=str(free_port()),
                 EMUCAP_EMU_HOME=str(case/"home"))
        env.pop("MESEN_BIN",None)
        if args.native:
            env["MESEN_BIN"]=str(args.native.resolve())
        w=Witness(case,env,args.bin/"emucap-mcp")
        launch=None
        try:
            w.process.initialize()
            w.call("bootstrap")
            launch=w.launch_frozen(system,rom)
            status=w.call("status")
            server=status["server_build"]
            binary=(args.native or default_binary()).resolve()
            assert Path(launch["binary"]).resolve()==binary
            side=json.loads(binary.with_name("emucap-mesen-build.json").read_bytes())
            host=launch["host_build"]
            inventory=side["runtime_components"]
            assert host["runtime_components"]==inventory
            digest=hashlib.sha256(json.dumps(inventory,sort_keys=True,separators=(",",":")).encode()).hexdigest()
            assert host["runtime_components_sha256"]==status["host_build"]["runtime_components_sha256"]==digest
            gen=case/"home"/"sessions"/env["EMUCAP_PORT"]/"generations"/launch["launch_id"]/"emulators"/"mesen2"
            core = staged_core(gen, inventory["native_core"])
            for file,expected in [(core,inventory["native_core_sha256"]),(core.with_name("Mesen.dll"),inventory["managed_assembly_sha256"]),(binary,side["binary_sha256"])]:
                assert hashlib.sha256(file.read_bytes()).hexdigest()==expected
            assert host["patchset_sha256"]==side["patchset_sha256"]
            def visit(addr):
                w.call("set_breakpoint",dict(kind="exec",memory_type="gameboyMemory",start=addr,end=addr,pause_on_hit=True))
                w.call("step",dict(unit="frames",count=500))
                assert any(e.get("pc")==addr for e in w.call("poll_events")["events"])
                w.call("clear_all_breakpoints")
            def writer(action,*,error=False,**kwargs):
                return w.call("debug",dict(operation="gb_wram_writer",known_capability_revision=w.call("status")["capability_revision"],
                        arguments=dict(action=action,**kwargs)),error=error)
            if phase=="origin":
                visit(0x150)
            else:
                w.call("load_state",dict(path=str(save)))
            writer("start",capacity=256)
            visit(0x220 if phase=="origin" else 0x230)
            receipt=writer("lookup",address=0xc100)
            if phase=="origin":
                assert receipt["known"]==2 and [r["last_write"]["dispatch"]["pc"] for r in receipt["matches"]]==[0x156,0x163], receipt
                w.call("save_state",dict(path=str(save)))
            else:
                assert receipt["known"]==0 and receipt["unknown"]==1 and receipt["matches"][0]["fetch"]["opcode"]==0x3c, receipt
                writer("start",capacity=1)
                w.call("step",dict(unit="instructions",count=6))
                refused=writer("lookup",address=0xc100,error=True)
                assert "incomplete native GB WRAM interval" in str(refused),refused
                writer("start",capacity=256)
                w.call("load_state",dict(path=str(save)))
                expired=writer("lookup",address=0xc100,error=True)
                assert "epoch changed" in str(expired) or "inactive" in str(expired),expired
                writer("start",capacity=256)
                w.call("write_memory",dict(memory_type="gameboyMemory",address=0xc100,hex="3c"))
                cancelled=writer("lookup",address=0xc100,error=True)
                assert "no active GB WRAM interval" in str(cancelled),cancelled
            receipt["host_build"]=dict(source=str(binary),patchset_sha256=host["patchset_sha256"],
                                       runtime_components_sha256=digest,**inventory)
            receipt["server_build"]=server
            result[phase]=receipt
        finally:
            try:
                if launch:
                    w.call("stop",dict(launch_id=launch["launch_id"]))
            finally:
                w.process.close()
    return result

if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native",type=Path)
    p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--header",type=Path,required=True)
    args=p.parse_args()
    for system in ("gb","gbc"):
        with tempfile.TemporaryDirectory() as tmp:
            print(json.dumps({system:run(args,system,Path(tmp))}),flush=True)
