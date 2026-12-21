#!/usr/bin/env python3
"""Compare native main RAM DMA delivery, resulting guest memory and dual CPU archives."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from dma_fixture import make, channels
from processor_clock import ROOT, Witness, free_port

CPU = "nds_scheduler_instruction"
BEAT = "nds_main_ram_dma_beat"
FENCE = "nds_main_ram_dma_fence"
CLASSES = ["frame_boundary", CPU, CPU + "_fence", BEAT, FENCE, "frame_completed"]


def refuse_forgery(cli, out, ref, cls, field, mask, match=None):
    bundle = out / ("changed-" + field) / Path(ref["bundle_path"]).name
    shutil.copytree(ref["bundle_path"], bundle)
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    segment = bundle / member["path"]
    events = [json.loads(line) for line in segment.read_bytes().splitlines()]
    event = next(e for e in events if e["class"] == cls and (not cls.endswith("_fence") or e["payload"]["closing"]) and (match is None or match(e["payload"])))
    event["payload"][field] ^= mask
    data = b"".join(json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events)
    segment.write_bytes(data)
    member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    encoded = json.dumps(manifest, separators=(",", ":")).encode()
    (bundle / "manifest.json").write_bytes(encoded)
    p = subprocess.run([cli, "verify-instruction-trace", bundle, "--manifest-sha256",
                        hashlib.sha256(encoded).hexdigest()], capture_output=True, text=True)
    assert p.returncode and "DMA" in p.stderr, (field, p.stderr)
    shutil.rmtree(bundle.parent)


def run(args, label, enabled, parts, lifecycle=None, mode=None):
    classes_requested = lifecycle.CLASSES if lifecycle else CLASSES
    out = args.output.resolve() / label
    out.mkdir(parents=True)
    cart = out / "dma.nds"
    make(cart, enabled, mode)
    (out / "bundles").mkdir()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(args.repo.resolve()), EMUCAP_EMU_HOME=str(out/"home"),
               EMUCAP_PORT=str(free_port()))
    relative = "adapters/desmume-nds/work/src/desmume/src/frontend/posix/build-headless/cli/desmume-cli"
    if args.binary:
        native = args.binary.resolve()
        env["EMUCAP_DESMUME_BIN"] = str(native)
    else:
        env.pop("EMUCAP_DESMUME_BIN", None)
        env.pop("EMUCAP_NDS_BRIDGE_BIN", None)
        native = args.repo.resolve() / relative
    sidecar = native.with_name("emucap-desmume-build.json")
    build = json.loads(sidecar.read_bytes())
    assert hashlib.sha256(native.read_bytes()).hexdigest() == build["binary_sha256"]
    lock = (args.repo/"adapters/desmume-nds/upstream.lock").read_text().splitlines()
    assert "DESMUME_PATCHSET_SHA256=" + build["patchset_sha256"] in lock
    bins = args.bin_dir.resolve()
    cli = bins / "emucap"
    w = Witness(out, env, bins/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system="nds", content_path=str(cart), display=False, sound=False))
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
        classes = {c["id"] for c in status["recording_capability"]["event_classes"]}
        assert set(classes_requested) <= classes, classes
        def capture(frames, classes, error=False):
            return w.call("debug", dict(operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(origin="next_frame_boundary",frames=frames,event_classes=classes,
                               output_root=str(out/"bundles"))), error=error)
        capture(1, [c for c in classes_requested if c != classes_requested[-2]], True)
        w.call("step",dict(unit="frames",count=1))
        refs = [capture(n, classes_requested) for n in parts]
        totals = []
        for ref in refs:
            assert ref["integrity"] == "complete", ref
            path=Path(ref["bundle_path"])
            totals.append(json.loads(subprocess.check_output([cli,"verify-instruction-trace",path,
                                           *([] if lifecycle else ["--require-nds-dma"]),"--manifest-sha256",ref["manifest_sha256"]])))
            rows=[json.loads(line) for file in sorted((path/"events").glob("*.ndjson"))
                  for line in file.read_bytes().splitlines()]
            if lifecycle:
                lifecycle.check_window(rows, totals[-1], mode)
                continue
            for frame in {e["frame"] for e in rows}:
                beats=[e["payload"] for e in rows if e["class"]==BEAT and e["frame"]==frame]
                for cpu,channel,width,source,dest,values in channels():
                    selected=[b for b in beats if b["cpu_id"]==cpu]
                    assert [b["value"] for b in selected] == (values if enabled else []), selected
                    for i,b in enumerate(selected):
                        assert (b["channel"],b["width"],b["source"],b["destination"],b["beat_index"],
                            b["batch_beats"]) == (channel,width,source+i*width,dest+i*width,i,len(values))
        for cpu,_,width,source,dest,values in channels():
            data=b"".join(v.to_bytes(width,"little") for v in values)
            for address,expected in ((source,data),(dest,data if enabled else bytes(len(data)))):
                result=w.call("read_memory",dict(memory_type=("arm9","arm7")[cpu],
                                   address=address,length=len(expected)))
                assert bytes.fromhex(result["hex"]) == expected, (cpu,address,result)
        start=totals[0]["f_start"]
        index=out/"campaign.jsonl"
        records=[dict(origin="next_frame_boundary",f_start=start,f_end=start+sum(parts)),
                 *[{k:r[k] for k in ("bundle_path","manifest_sha256")} for r in refs]]
        index.write_text("".join(json.dumps(x)+"\n" for x in records))
        campaign=json.loads(subprocess.check_output([cli,"verify-instruction-campaign",index]))
        runtime=campaign["runtime"]
        assert runtime["emulator_build"]==build["binary_sha256"]
        assert runtime["emulator_patchset_sha256"]==build["patchset_sha256"]
        assert runtime["emulator_upstream_revision"]==build["commit"]
        (out/"installed-identity.json").write_text(json.dumps(dict(
            binary=str(native), binary_sha256=build["binary_sha256"], patchset_sha256=build["patchset_sha256"],
            sidecar_sha256=hashlib.sha256(sidecar.read_bytes()).hexdigest(),
            default_discovery=args.binary is None),indent=2)+"\n")
        if lifecycle:
            lifecycle.check_campaign(cli,out,campaign,mode,label,refs)
        else:
            dma=campaign["nds_dma"]
            assert dma["beats_by_cpu"]==([3*sum(parts),4*sum(parts)] if enabled else [0,0]),dma
            if label=="whole":
                for field,mask in (("next_arm7_ordinal",1),("source",1),("sequence",1)):
                    refuse_forgery(cli,out,refs[0],BEAT,field,mask)
                refuse_forgery(cli,out,refs[0],FENCE,"native_count",1)
        (out/"result.json").write_text(json.dumps(campaign,indent=2)+"\n")
        return index
    finally:
        try:
            if launch:
                w.call("stop",dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path)
    p.add_argument("--repo",type=Path,default=ROOT)
    p.add_argument("--bin-dir",type=Path,required=True)
    p.add_argument("--output",type=Path,required=True)
    args=p.parse_args()
    split=run(args,"split",True,[1,1])
    whole=run(args,"whole",True,[2])
    comparison=subprocess.check_output([args.bin_dir/"emucap","compare-instruction-campaigns",split,whole])
    (args.output/"comparison.json").write_bytes(comparison)
    run(args,"dma-disabled",False,[2])
