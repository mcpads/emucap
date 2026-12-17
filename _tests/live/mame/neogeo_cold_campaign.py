#!/usr/bin/env python3
"""Compare two managed Neo Geo BIOS-vector launches and release each verified member."""
from contextlib import contextmanager, ExitStack
import argparse
import hashlib
import struct
import json
import os
from pathlib import Path
import sys
import tempfile

from neogeo_recording import BIOS, ROOT, Witness, free_port
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import campaign_stream
from neogeo_cold_forgery import verify as verify_forgery


@contextmanager
def session(args, folder):
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(args.repo),
               EMUCAP_EMU_HOME=str(folder / "home"))
    if args.bin == (args.repo / "target/release").resolve():
        env.pop("EMUCAP_NEOGEO_BRIDGE_BIN", None)
    else:
        env["EMUCAP_NEOGEO_BRIDGE_BIN"] = str(args.bin / "emucap-mame-neogeo-bridge")
    for key in ("MAME_BIN", "EMUCAP_MAME_RAW_BIN"):
        env.pop(key, None)
    env[BIOS[args.system][0]] = str(args.bios)
    if args.hash_dir:
        env["EMUCAP_NEOGEO_HASH_PATH"] = str(args.hash_dir)
    if args.native:
        env["EMUCAP_NEOGEO_MAME_BIN"] = str(args.native)
    else:
        env.pop("EMUCAP_NEOGEO_MAME_BIN", None)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = {}
    try:
        w.process.initialize()
        plan = w.call("launch_plan", dict(system=args.system, content_path=str(args.content)))
        if plan.get("next_action", {}).get("kind") == "review_input":
            plan = w.call("launch_plan", plan["next_action"]["then_call"]["arguments"])
        launch = w.call("launch", dict(plan["preferred_launcher"]["args"], display=False,
                        sound=False, start_frozen=True, execution_profile="instruction_recording"))
        st = w.call("status")
        assert st["state"] == "frozen" and st["frame"] == 0
        yield w, st, folder
    finally:
        if launch.get("launch_id"):
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def last_fence(ref):
    root = Path(ref["bundle_path"])
    manifest = json.loads((root / "manifest.json").read_bytes())
    for member in reversed(manifest["members"]):
        if member["role"] != "events":
            continue
        with (root / member["path"]).open("rb") as file:
            file.seek(max(0, member["bytes"] - 3*65536))
            for line in reversed(file.read().splitlines()):
                if b'_fence"' in line:
                    event = json.loads(line)
                    if event["payload"].get("closing"):
                        return dict(frame=event["frame"],tick=event["clock"]["tick"],
                                    ordinal=event["payload"]["ordinal"],epoch=event["payload"]["epoch"])
    raise ValueError("complete cold CPU archive lacks its native closing fence")


def failure_summary(args, run, window, folder, ref, error, last, start, end):
    report = dict(system=args.system,campaign=run,window=window,requested=[start,end],
                  max_host_ms=60000,reason=str(error),last_complete=last)
    if ref:
        report["reference"]={k:v for k,v in ref.items() if k!="bundle_path"}
        root = Path(ref["bundle_path"])
        manifest = json.loads((root/"manifest.json").read_text())
        for key in ("terminal","scope","loss","cleanup","runtime"):
            report[key]=manifest.get(key)
        for member in manifest["members"]:
            if member["role"]!="events": continue
            fences=[]
            with (root/member["path"]).open("rb") as f:
                for line in f:
                    if b'_fence"' in line:
                        row=json.loads(line)
                        fences.append([row["class"],row["frame"],row["clock"],row["payload"]])
            report.setdefault("fences",[]).extend(fences)
    logs=list((folder/"home").rglob("mame-neogeo.log")) + [folder/"mcp-stderr.log"]
    report["log_tails"]={}
    for path in logs:
        if path.is_file():
            with path.open("rb") as f:
                f.seek(max(0,path.stat().st_size-8192))
                report["log_tails"][path.name]=f.read().decode(errors="replace").splitlines()[-25:]
    args.output.with_suffix(".failed.json").write_text(json.dumps(report, indent=2)+"\n")


def campaign(args, proc, run, width, w, st, folder):
    cpu = "neogeo_m68k_instruction_block" if args.packed else "neogeo_m68k_instruction"
    scalar_hash = hashlib.sha256(b"emucap-guest-dispatch-v1\0") if args.scalar_oracle else None
    last_complete = None
    campaign_stream.begin(proc, "launch_first_instruction", 0, args.frames)
    for index, start in enumerate(range(0, args.frames, width)):
        end = min(args.frames, start + width)
        fence = "neogeo_m68k_launch_fence" if start == 0 else "neogeo_m68k_instruction_fence"
        origin = "launch_first_instruction" if start == 0 else "next_frame_boundary"
        r = None
        try:
            r = w.call("debug", dict(operation="record_window",
                known_capability_revision=st["capability_revision"], arguments=dict(
                    frames=end-start, origin=origin,
                    event_classes=["frame_boundary", fence, cpu, "frame_completed"],
                    output_root=str(folder), limits=dict(max_bytes=64*1024**2, max_host_ms=60000))))
            if r.get("integrity") != "complete":
                raise RuntimeError("producer returned an incomplete interval")
        except Exception as error:
            failure_summary(args,run,index+1,folder,r,error,last_complete,start,end)
            raise
        if scalar_hash:
            root = Path(r["bundle_path"])
            manifest = json.loads((root / "manifest.json").read_bytes())
            for member in manifest["members"]:
                if member["role"] == "events":
                    with (root / member["path"]).open("rb") as log:
                        for line in log:
                            row=json.loads(line)
                            if row["class"] != "neogeo_m68k_instruction":
                                continue
                            keys=["pc","opcode","sr",*[f"d{i}" for i in range(8)],*[f"a{i}" for i in range(8)],"usp","ssp"]
                            scalar_hash.update(struct.pack("<QQ21I",row["frame"],row["clock"]["tick"],*[row["payload"][k] for k in keys]))
        if args.forgery and run == 1 and index == 0:
            verify_forgery(args.bin / "emucap", r["bundle_path"], args.packed)
        closed = last_fence(r)
        try:
            campaign_stream.release_window(proc, r, folder, run, index + 1, end)
        except Exception as error:
            failure_summary(args,run,index+1,folder,r,error,last_complete,start,end)
            raise
        last_complete = dict(f_end=end,manifest_sha256=r["manifest_sha256"],native=closed)
        if index % 20 == 0:
            print(f"{args.system} campaign {run} field {end}/{args.frames}", flush=True)
    return scalar_hash.hexdigest() if scalar_hash else None


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bios", "content", "bin", "output", "repo", "hash-dir", "native"):
        p.add_argument("--"+name, type=lambda s: Path(s).resolve(), required=name in ("bios","content","bin","output"), default=ROOT if name=="repo" else None)
    p.add_argument("--system", choices=BIOS, required=True)
    p.add_argument("--scalar-oracle", action="store_true", help="also project every scalar row to the packed layout for a short independent comparison")
    p.add_argument("--packed", action="store_true")
    p.add_argument("--forgery", action="store_true")
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--widths", type=int, nargs=2, default=[2,3])
    a = p.parse_args()
    assert a.frames > 0 and  all(1 <= n <= (16 if a.packed else 4) for n in a.widths)
    assert not (a.packed and a.scalar_oracle)
    scalar_digests=[]
    # Start both independent managed generations before consuming either. A later CLI
    # deployment cannot change the identity of the waiting, still-frozen second machine.
    with ExitStack() as stack:
        proc = stack.enter_context(campaign_stream.compare(a.bin / "emucap"))
        hosts = []
        for _ in a.widths:
            folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="neo-managed-cold-")))
            hosts.append(stack.enter_context(session(a, folder)))
        for run,(width,host) in enumerate(zip(a.widths,hosts),1):
            scalar_digests.append(campaign(a,proc,run,width,*host))
        result = campaign_stream.finish(proc)
    if a.scalar_oracle:
        assert scalar_digests[0] == scalar_digests[1]
        result["scalar_as_block_dispatch_sha256"] = scalar_digests[0]
    a.output.write_text(json.dumps(result, indent=2)+"\n")
