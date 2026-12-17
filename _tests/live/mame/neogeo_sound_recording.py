"""Check MAME Neo Geo Z80 archives against the local M1 cartridge ROM or CD program."""
import argparse
import hashlib
import json
import os
import subprocess
import zipfile
from pathlib import Path

from neogeo_recording import BIOS, ROOT, Witness, campaign, free_port, verify_region_table

OP = "neogeo_z80_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def disc_program(data_track, name):
    with data_track.open("rb") as stream:
        def sector(i):
            stream.seek(i*2352 + 16)
            return stream.read(2048)
        pvd = sector(16)
        assert pvd[:7] == b"\x01CD001\x01"
        start, size = int.from_bytes(pvd[158:162], "little"), int.from_bytes(pvd[166:170], "little")
        for i in range((size+2047)//2048):
            data, cursor = sector(start+i), 0
            while cursor < len(data) and data[cursor]:
                row = data[cursor:cursor+data[cursor]]
                cursor += len(row)
                if row[33:33+row[32]].split(b";")[0].upper() == name.upper().encode():
                    at, length = int.from_bytes(row[2:6],"little"), int.from_bytes(row[10:14],"little")
                    return b"".join(sector(at+j) for j in range((length+2047)//2048))[:length]
    raise ValueError(f"missing {name} in ISO9660 data track")


def inspect(args, member, program):
    bundle = Path(member["bundle_path"])
    proof = json.loads(subprocess.check_output([args.bin/"emucap", "verify-instruction-trace", bundle,
                                               "--manifest-sha256", member["manifest_sha256"]]))
    firmware = None
    if args.system == "neogeo_mvs":
        with zipfile.ZipFile(args.bios) as bios:
            firmware = bios.read("sm1.sm1")
    clocks = []
    lanes = {}
    rows = []
    compared = 0
    for segment in sorted((bundle/"events").glob("*.ndjson")):
        for line in segment.open():
            event = json.loads(line)
            row, tick = event["payload"], event["clock"]["tick"]
            if event["class"] == FENCE:
                clocks.append([tick, row])
            elif event["class"] == OP:
                kind, offset = row["map_kind"], row["map_offset"]
                lanes[kind] = lanes.get(kind, 0)+1
                if kind == 1:
                    assert program[offset if offset < 0x10000 else offset-0x10000] == row["opcode"]
                    compared += 1
                if kind == 2:
                    assert firmware is not None and firmware[offset] == row["opcode"]
                    compared += 1
                if kind == 4 and offset < len(program) and program[offset] == row["opcode"]:
                    compared += 1
                rows.append([tick, {k:v for k,v in row.items() if k not in ("ordinal","epoch")}])
    assert len(clocks)==2 and clocks[1][1]["ordinal"]-clocks[0][1]["ordinal"]==len(rows)
    assert proof["instruction_records"] == len(rows)
    relative = [[t-clocks[0][0],row] for t,row in rows]
    return dict(count=len(rows),kind_counts=lanes,reference_hits=compared,fences=clocks,
                hash=hashlib.sha256(json.dumps(relative,sort_keys=True,separators=(",",":")).encode()).hexdigest())


def run(args, program, directory, frames, classes=CLASSES, inspect_window=inspect):
    directory.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(directory/"home"),
               EMUCAP_REPO_ROOT=str(ROOT),
               EMUCAP_NEOGEO_BRIDGE_BIN=str(args.bin/"emucap-mame-neogeo-bridge"))
    for key in ("EMUCAP_NEOGEO_MAME_BIN","MAME_BIN","EMUCAP_MAME_RAW_BIN"):
        env.pop(key,None)
    if args.binary:
        env["EMUCAP_NEOGEO_MAME_BIN"]=str(args.binary)
    env[BIOS[args.system][0]] = str(args.bios)
    if args.hash_dir:
        env["EMUCAP_NEOGEO_HASH_PATH"] = str(args.hash_dir)
    w = Witness(directory, env, args.bin/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call("launch_plan", dict(system=args.system,content_path=str(args.content)))
        if plan.get("next_action",{}).get("kind")=="review_input":
            plan=w.call("launch_plan",plan["next_action"]["then_call"]["arguments"])
        assert plan["ready_to_launch"],plan
        launch=w.call("launch",{**plan["preferred_launcher"]["args"],"display":False,"sound":False})
        source=Path(launch["binary"]).resolve()
        assert source==(args.binary or ROOT/"adapters/mame-neogeo/work/mame").resolve()
        sidecar=json.loads((source.parent/"emucap-mame-build.json").read_text())
        with (source.parent/"mame.raw").open("rb") as stream:
            assert sidecar["binary_sha256"]==hashlib.file_digest(stream,"sha256").hexdigest()
        assert sidecar["wrapper_sha256"]==hashlib.sha256(source.read_bytes()).hexdigest()
        status=w.call("status")
        assert set(classes) <= {c["id"] for c in status["recording_capability"]["event_classes"]}
        if status["state"]!="frozen": w.call("pause")
        table=verify_region_table(args,w.call("get_rom_info"))
        basis=getattr(args,"shared_save",None)
        if basis:
            assert hashlib.sha256(basis.read_bytes()).hexdigest()==args.shared_save_sha256
            loaded=w.call("load_state",{"path":str(basis)})
            assert loaded["status"]=="completed" and loaded["frame"]==args.start_frame-1, loaded
        parked=w.call("status")["frame"]
        while parked < args.start_frame-1:
            n=min(args.start_frame-1-parked,status["execution_limits"]["frame"]["max_count"])
            assert w.call("step",dict(unit="frames",count=n))["status"]=="completed"
            parked=w.call("status")["frame"]
        path=basis or directory/"origin.state"
        if basis is None:
            w.call("save_state",{"path":str(path)})
        w.call("step",dict(unit="frames",count=1))
        output=directory/"bundles";output.mkdir()
        def record(n):
            return w.call("debug",dict(operation="record_window",known_capability_revision=status["capability_revision"],
                     arguments=dict(frames=n,origin="next_frame_boundary",event_classes=classes,
                                    output_root=str(output),limits={"max_host_ms":30000})))
        runs=[record(n) for n in frames]
        measured=[inspect_window(args,r,program) for r in runs]
        receipt=campaign(args.bin/"emucap",directory,"campaign",runs)
        w.call("load_state",{"path":str(path)})
        w.call("step",dict(unit="frames",count=1))
        replay=[inspect_window(args,record(n),program) for n in frames]
        for a,b in zip(measured,replay):
            assert a["fences"][0][1]["epoch"]!=b["fences"][0][1]["epoch"]
            assert a["hash"]==b["hash"] and a["kind_counts"]==b["kind_counts"],(a,b)
        assert receipt["runtime"]["emulator_build"]==sidecar["binary_sha256"]
        assert receipt["runtime"]["emulator_patchset_sha256"]==sidecar["patchset_sha256"]
        result=dict(windows=measured,replay=replay,campaign=receipt,regions=table["canonical_sha256"],host=sidecar)
        if basis:
            assert hashlib.sha256(basis.read_bytes()).hexdigest()==args.shared_save_sha256
            result["shared_native_save"]={"sha256":args.shared_save_sha256,"frame":args.start_frame-1}
        (directory/"result.json").write_text(json.dumps(result,indent=2)+"\n")
        return result
    finally:
        try:
            if launch:w.call("stop",dict(launch_id=launch["launch_id"]))
        finally:w.process.close()


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system",required=True,choices=BIOS)
    for name in ("bin","bios","content","output"):
        p.add_argument("--"+name,type=Path,required=True)
    p.add_argument("--binary",type=Path,help="Pinned native wrapper; defaults to managed discovery")
    p.add_argument("--hash-dir",type=Path)
    p.add_argument("--data-track",type=Path)
    p.add_argument("--bios-window",action="store_true", help="Compare an MVS SM1 boot interval")
    p.add_argument("--start-frame",type=int,default=80)
    args=p.parse_args()
    for k,v in vars(args).items():
        if isinstance(v,Path):setattr(args,k,v.resolve())
    args.output.mkdir(parents=True)
    if args.system=="neogeo_cd":
        program=disc_program(args.data_track,"Z80.Z80")
    else:
        with zipfile.ZipFile(args.content) as cart:program=cart.read("093-m1.m1")
    split=run(args,program,args.output/"split",[1,1])
    whole=run(args,program,args.output/"whole",[2])
    subprocess.run([args.bin/"emucap","compare-instruction-campaigns",args.output/"split/campaign.jsonl",
                    args.output/"whole/campaign.jsonl"],check=True)
    result=whole["windows"][0]
    expected_kind = 2 if args.bios_window else 4 if args.system=="neogeo_cd" else 1
    assert result["count"] and result["reference_hits"]==result["count"], result
    assert result["kind_counts"] == {expected_kind:result["count"]}, result
    print(result["count"],result["reference_hits"],result["kind_counts"])


if __name__=="__main__":
    main()
