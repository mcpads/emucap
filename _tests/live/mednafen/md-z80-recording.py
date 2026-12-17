"""Verify native MD sound Z80 instructions, CPU handoff, HALT refresh and held reset/bus."""
import argparse
import hashlib
import json
from host_identity import host_environment, verify_launch, verify_bundle_host
from pathlib import Path
import runpy
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

OP = "md_z80_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]
PROGRAM = bytes.fromhex("31 e0 1f 01 34 12 3e 09 08 dd 21 78 56 ed 46 fb 00 76 18 fd")
HANDLER = bytes.fromhex("3c fb ed 4d")
# Write the nine low-first bank bits for 68K address 0x008000, then fetch there.
BANK_PROGRAM = bytes.fromhex("3e 01 32 00 60 af 06 08 32 00 60 10 fb c3 00 80")
BANK_TARGET = bytes.fromhex("3e 42 76")


def cartridge(path, mode):
    runpy.run_path(str(Path(__file__).with_name("md-processor-clock.py")))["fixture"](path)
    rom = bytearray(path.read_bytes())
    struct.pack_into(">I", rom, 4, 0x400)
    code = bytearray()
    def write(address, value, word=False):
        code.extend(struct.pack(">HHI", 0x33fc if word else 0x13fc, value, address))
    if mode != "reset":
        write(0xa11100, 0x100, True)
        write(0xa11200, 0x100, True)
        program = BANK_PROGRAM if mode == "bank" else PROGRAM
        if mode == "bank":
            rom[0x8000:0x8000+len(BANK_TARGET)] = BANK_TARGET
        for base, part in [(0, program), (0x38, HANDLER)]:
            for i, byte in enumerate(part):
                write(0xa00000 + base + i, byte)
        if mode in ("active","bank","chip-reset"):
            write(0xa11100, 0, True)
        if mode == "chip-reset":
            # Wait for HALT, then reset only the Z80. Its RAM keeps the program.
            code.extend(bytes.fromhex("303c 0100 51c8 fffe"))
            write(0xa11200, 0, True)
            write(0xa11200, 0x100, True)
    code.extend(bytes.fromhex("60fe"))
    rom[0x400:0x400+len(code)] = code
    struct.pack_into(">H", rom, 0x18e, sum(v[0] for v in struct.iter_unpack(">H", rom[0x200:])) & 65535)
    path.write_bytes(rom)


def session(args, folder, rom, mode):
    folder.mkdir()
    (folder/"bundles").mkdir()
    env = host_environment(args.binary, EMUCAP_EMU_HOME=str(folder/"home"),
               EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT))
    w = Witness(folder, env, args.bin/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch",dict(system="md",content_path=str(rom),display=False,sound=False,
                                      start_frozen=True,**({} if mode in ("restore","real-late") else {"execution_profile":"repeatable"})))
        status = w.call("status")
        verify_launch(launch, args.binary)
        assert {OP,FENCE,"md_cpu_instruction","md_instruction_fence"} <= {x["id"] for x in status["recording_capability"]["event_classes"]}
        def capture(frames, cold=False, cap=None):
            options = dict(frames=frames, origin="reset_release" if cold else "next_frame_boundary",
                           output_root=str(folder/"bundles"), event_classes=CLASSES, limits={"max_host_ms":30000})
            if cap is not None:
                options["limits"]["max_events"] = cap
            if cold:
                movie=folder/"neutral.movie"
                movie.write_text("".join(f"{f}:\n" for f in range(frames)))
                options.update(input_path=str(movie),require_repeatable=True)
            result=w.call("debug",dict(operation="record_window",known_capability_revision=status["capability_revision"],arguments=options))
            root=Path(result["bundle_path"])
            verify_bundle_host(root, launch)
            checked=subprocess.run([args.bin/"emucap","verify-instruction-trace",root,"--manifest-sha256",result["manifest_sha256"]],
                                   capture_output=True,text=True)
            if cap is not None:
                assert checked.returncode and result["dropped"]>0, result
                return dict(dropped=result["dropped"])
            assert checked.returncode==0, checked.stderr
            rows=[]; fences=[]
            for part in sorted((root/"events").glob("*.ndjson")):
                for line in part.open():
                    e=json.loads(line)
                    if e["class"] == OP:
                        rows.append((e["clock"]["tick"],e["payload"]))
                    if e["class"] == FENCE:
                        fences.append((e["clock"]["tick"],e["payload"]))
            assert len(fences)==2 and not fences[0][1]["closing"] and fences[1][1]["closing"]
            first,last=[f[1] for f in fences]
            parked = w.call("get_state")["sound_z80_position"]
            assert parked["valid"] and parked["next_ordinal"] == last["ordinal"] and parked["tick"] == fences[-1][0]
            for key in ("epoch","reset_asserted","bus_requested","halted","halt_refreshes","irq_entries"):
                assert parked[key] == last[key], (key,parked,last)
            assert last["ordinal"]-first["ordinal"] == len(rows)
            assert [r["ordinal"] for t,r in rows]==list(range(first["ordinal"],last["ordinal"]))
            if rows:
                assert fences[0][0]<=rows[0][0] and rows[-1][0]<fences[1][0]
            normalized = [[t,{k:v for k,v in r.items() if k not in ("ordinal","epoch")}] for t,r in rows]
            def fingerprint(stream):
                return hashlib.sha256(json.dumps(stream,separators=(",",":"),sort_keys=True).encode()).hexdigest()
            digest=fingerprint(normalized)
            relative=fingerprint([[t-fences[0][0],r] for t,r in normalized])
            return dict(count=len(rows),first=rows[:16],last=rows[-3:],fences=fences,digest=digest,relative_digest=relative,bundle=result['bundle_path'],manifest=result['manifest_sha256'])
        captures=[]
        if mode=="real":
            for count in (3, 16, 60, 120):
                captures.append(capture(count,True))
                if captures[-1]["count"]:break
            assert captures[-1]["count"], "no active sound program in the sampled commercial windows"
        elif mode=="real-late":
            for frames in (120,180,300,600):
                w.call("step",dict(unit="frames",count=frames))
                captures.append(capture(1))
                if captures[-1]["count"] and not captures[-1]["fences"][-1][1]["reset_asserted"]:
                    break
            assert captures[-1]["count"], "no active Z80 code after boot in commercial samples"
        elif mode=="restore":
            w.call("step", dict(unit="frames",count=3))
            save=folder/"after-handoff.state"
            w.call("save_state",dict(path=str(save)))
            before=capture(1)
            w.call("load_state",dict(path=str(save)))
            restored=capture(1)
            assert before["fences"][0][1]["epoch"]!=restored["fences"][0][1]["epoch"]
            assert before["count"] and before["relative_digest"]==restored["relative_digest"], (before,restored)
            captures.extend((before,restored))
        else:
            sample=capture(3,True)
            captures.append(sample)
            first=sample["first"];open_f,close_f=sample["fences"]
            assert open_f[0]==0 and open_f[1]["ordinal"]==0 and open_f[1]["reset_asserted"]
            if mode=="active":
                assert [(r["pc"],r["opcode"]) for t,r in first[:9]]==[(0,0x31),(3,1),(6,0x3e),(8,8),(9,0xdd),(13,0xed),(15,0xfb),(16,0),(17,0x76)], first
                assert [t for t,r in first[:9]]==[0,10,20,27,31,45,53,57,61], first
                assert first[1][1]["sp"]==0x1fe0 and first[2][1]["bc"]==0x1234
                assert first[4][1]["af2"]>>8==9 and first[5][1]["ix"]==0x5678
                assert close_f[1]["halt_refreshes"]>100 and close_f[1]["irq_entries"]>0, sample
                assert any(r["pc"]==0x38 and r["opcode"]==0x3c for t,r in first)
                captures.append(capture(1,True,cap=4))
            elif mode == "chip-reset":
                boots=[(t,r) for t,r in first if r["pc"]==0]
                assert len(boots)==2 and boots[0][0]==0 and boots[1][0]>61, first
                assert boots[1][1]["ordinal"]==9 and boots[1][1]["sp"]==0, boots
            elif mode=="bank":
                tail=sample["last"]
                assert [(r["pc"],r["opcode"],r["bank"]) for t,r in tail[-2:]] == [(0x8000,0x3e,0x8000),(0x8002,0x76,0x8000)], tail
                assert tail[-1][1]["af"] >> 8 == 0x42
                assert close_f[1]["halt_refreshes"]>100 and close_f[1]["irq_entries"]==0
            else:
                assert sample["count"]==0 and close_f[0]==0 and close_f[1]["halt_refreshes"]==0, sample
                assert close_f[1]["reset_asserted"]==(mode=="reset") and close_f[1]["bus_requested"]==(mode=="bus"), sample
        (folder/"result.json").write_text(json.dumps(captures,indent=2)+"\n")
        return captures[-1] if mode in ("real","real-late") else captures[0]
    finally:
        try:
            if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
        finally:w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,help="Pin a native binary (default: use managed discovery)")
    for key in ("bin","output"):p.add_argument("--"+key,type=Path,required=True)
    p.add_argument("--real",type=Path)
    args=p.parse_args()
    args.output=args.output.resolve();args.output.mkdir()
    args.bin=args.bin.resolve(strict=True)
    results={}
    for mode in ("active","bank","bus","reset","chip-reset"):
        rom=args.output/(mode+".md")
        cartridge(rom,mode)
        results[mode]=session(args,args.output/mode,rom,mode)
        if mode=="active":
            second=session(args,args.output/"active-repeat",rom,mode)
            assert second["digest"]==results[mode]["digest"] and second["fences"]==results[mode]["fences"]
    session(args,args.output/"restore",args.output/"active.md","restore")
    if args.real:
        rom=args.real.resolve(strict=True)
        results["real"]=session(args,args.output/"real",rom,"real")
        second=session(args,args.output/"real-repeat",rom,"real")
        assert second["digest"]==results["real"]["digest"] and second["fences"]==results["real"]["fences"]
        results["real-late"]=session(args,args.output/"real-late",rom,"real-late")

    (args.output/"result.json").write_text(json.dumps(results,indent=2)+"\n")
