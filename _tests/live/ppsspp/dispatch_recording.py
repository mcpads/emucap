"""Verify Allegrex dispatch recordings across two managed launches and a restored VBlank."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, core_binary, free_port

OP = "psp_allegrex_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def receipt(cli, folder, label, runs, synthetic, entry_pc=None):
    manifests = [json.loads((Path(r["bundle_path"]) / "manifest.json").read_text()) for r in runs]
    scope = dict(origin=manifests[0]["scope"]["origin"], f_start=manifests[0]["scope"]["f_start"],
                 f_end=manifests[-1]["scope"]["f_end"])
    index = folder / (label + ".jsonl")
    index.write_text("".join(json.dumps(i)+"\n" for i in [scope, *[
        {k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in runs]]))
    proof = json.loads(subprocess.check_output([cli, "verify-instruction-campaign", index]))
    digest = hashlib.sha256()
    first = None
    delay = transfer = count = 0
    for run, manifest in zip(runs, manifests):
        assert manifest["terminal"]["integrity"] == "complete", manifest["terminal"]
        assert manifest["cleanup"]["hooks"] == manifest["cleanup"]["sink"] == "released"
        path = Path(run["bundle_path"])
        checked = json.loads(subprocess.check_output([cli, "verify-instruction-trace", path,
                             "--manifest-sha256", run["manifest_sha256"]]))
        assert checked["producer_coverage"]["status"] == "native_ordinals"
        for member in sorted((path / "events").glob("*.ndjson")):
            with member.open() as stream:
                for line in stream:
                    event = json.loads(line)
                    if event["class"] != OP:
                        continue
                    payload = event["payload"]
                    assert event["clock"]["domain"] == "ppsspp.core_timing"
                    assert bytes.fromhex(payload["gpr_le"])[:4] == bytes(4)
                    assert payload["fcr31"] >> 23 & 1 == payload["fpcond"]
                    if first is None:
                        first = dict(pc=payload["pc"], opcode=payload["opcode"], ordinal=payload["ordinal"],
                                     tick=event["clock"]["tick"], frame=event["frame"])
                        if entry_pc is not None:
                            assert first == dict(pc=entry_pc, opcode=payload["opcode"], ordinal=0, tick=0, frame=0)
                    count += 1
                    delay += payload["delay_slot"]
                    if synthetic:
                        assert payload["opcode"] != 0x340ADEAD
                        if payload["opcode"] == 0x48690015:
                            assert bytes.fromhex(payload["vfpu_bits_le"])[84:88] == b"\x00\x00\x80\x3f"
                            transfer += 1
                    for key in ("ordinal", "epoch"):
                        del payload[key]
                    digest.update(json.dumps([event["clock"]["tick"],payload],sort_keys=True,separators=(",",":")).encode()+b"\n")
    assert count > 0 and delay and (transfer or not synthetic), (count, delay, transfer)
    return dict(first=first, campaign=proof, digest=digest.hexdigest(), count=count, delay_slots=delay, vfpu_transfers=transfer)


def elf_entry_word(path):
    data = path.read_bytes()
    assert data[:6] == b"\x7fELF\x01\x01"
    entry, offset = struct.unpack_from("<II", data, 24)
    stride, count = struct.unpack_from("<HH", data, 42)
    for i in range(count):
        kind, base, vaddr, _, size = struct.unpack_from("<5I", data, offset+i*stride)
        if kind == 1 and vaddr <= entry and entry+4 <= vaddr+size:
            return struct.unpack_from("<I", data, base+entry-vaddr)[0]
    raise AssertionError("ELF entry is outside all loaded file bytes")


def launch(args, folder, partitions, admission=False):
    folder.mkdir()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(folder/"home"),
               EMUCAP_PORT=str(free_port()),
               EMUCAP_PSP_BRIDGE_BIN=str(core_binary(args.bin, "emucap-ppsspp-bridge")))
    if args.native:
        env["EMUCAP_PPSSPP_BIN"] = str(args.native)
    w = Witness(folder, env, core_binary(args.bin, "emucap-mcp"))
    session = None
    try:
        w.process.initialize()
        session = w.call("launch", dict(system="psp", content_path=str(args.rom), display=False, sound=False, **({"start_frozen":True,"execution_profile":"repeatable"} if args.repeatable else {})))
        status = w.call("status")
        assert status["state"] == "frozen", status
        if args.repeatable:
            generation=session["execution_profile"]
            repeatability=status["recording_capability"]["repeatability"]
            assert generation["id"]==repeatability["profile"]=="ppsspp_psp_repeatable"
            assert generation["conditions_sha256"]==repeatability["conditions_sha256"]
            assert set(repeatability["origins"]) == {"next_frame_boundary", "launch_first_instruction", "external_save_alignment"}
        else:
            assert status["recording_capability"].get("repeatability") is None
        assert set(CLASSES) <= {x["id"] for x in status["recording_capability"]["event_classes"]}
        def step(n):
            terminal = w.call("step", {"unit":"frames","count":n})
            assert terminal["status"] == "completed"
        save = folder/"before.state"
        if not args.launch_origin:
            step(args.start_frame-1)
            w.call("save_state", {"path":str(save)})
            step(1)
        bundles = folder/"bundles"
        bundles.mkdir()
        def record(n, cold=False, error=False, **options):
            options.setdefault("limits", {}).setdefault("max_host_ms", 120000)
            return w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                          arguments=dict(frames=n, require_repeatable=args.repeatable, origin="launch_first_instruction" if cold else "next_frame_boundary",
                              event_classes=["frame_boundary", OP, "psp_allegrex_launch_fence", "frame_completed"] if cold else CLASSES,
                              output_root=str(bundles), **options)), error=error)
        def expect_stale():
            response = record(1, cold=True, error=True)
            assert "no longer at the original boot boundary" in json.dumps(response), response
        if admission:
            address = dict(memory_type="main",address=0)
            original = w.call("read_memory",dict(**address,length=1))["hex"]
            w.call("save_state", {"path":str(save)})
            w.call("write_memory",dict(**address,hex=original))
            expect_stale()
            w.call("load_state", {"path":str(save)})
            expect_stale()
            w.call("reset")
            expect_stale()
            return
        runs = [record(n, args.launch_origin and i == 0) for i,n in enumerate(partitions)]
        entry_pc = status["launch_start"]["pc"] if args.launch_origin else None
        out = receipt(args.bin/"emucap",folder,"partition",runs,args.synthetic,entry_pc)
        if args.launch_origin and args.synthetic:
            assert out["first"]["opcode"] == elf_entry_word(args.rom)
        if len(partitions)>1:
            restore_frames = 1 if args.launch_origin else sum(partitions)
            if args.launch_origin:
                expect_stale()
                w.call("save_state", {"path":str(save)})
                step(1)
                out["before_restore"] = receipt(args.bin/"emucap",folder,"before_restore",[record(restore_frames)],args.synthetic)
            w.call("load_state", {"path":str(save)})
            if args.launch_origin:
                expect_stale()
            step(1)
            repeat = receipt(args.bin/"emucap",folder,"restore",[record(restore_frames)],args.synthetic)
            out["restore"] = repeat
            short = record(1, limits={"max_events":4})
            path = Path(short["bundle_path"])
            partial = json.loads((path/"manifest.json").read_text())
            assert partial["terminal"]["execution_outcome"]=="loss_detected" and partial["cleanup"]["hooks"]=="released"
            rejected=subprocess.run([args.bin/"emucap","verify-instruction-trace",path,"--manifest-sha256",short["manifest_sha256"]],capture_output=True)
            assert rejected.returncode
            out["bounded_loss"]=partial["loss"]
        (folder/"result.json").write_text(json.dumps(out,indent=2)+"\n")
        return out
    finally:
        try:
            if session:
                w.call("stop", {"launch_id":session["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("output", "rom", "bin"):
        p.add_argument("--"+key, type=Path, required=True)
    p.add_argument("--native", type=Path, help="override the managed headless executable")
    p.add_argument("--launch-origin", action="store_true", help="record the partial HLE boot frame before the first guest dispatch")
    p.add_argument("--synthetic", action="store_true")
    p.add_argument("--repeatable",action="store_true")
    p.add_argument("--require-cold-equality", action="store_true",
                   help="require the independent launches to produce an identical full guest stream")
    p.add_argument("--start-frame", type=int, default=8)
    args = p.parse_args()
    if args.launch_origin and not args.repeatable:
        p.error("--launch-origin requires --repeatable")
    args.output = args.output.resolve()
    args.rom = args.rom.resolve(strict=True)
    args.bin = args.bin.resolve(strict=True)
    if args.native:
        args.native = args.native.resolve(strict=True)
    args.output.mkdir(parents=True)
    runs = [launch(args,args.output/f"launch-{i}",partition) for i,partition in enumerate(([1,1],[2]),1)]
    if args.launch_origin and args.synthetic:
        launch(args, args.output/"admission", [], admission=True)
    equal = runs[0]["digest"] == runs[1]["digest"]
    restored = runs[0].get("before_restore", runs[0])["digest"] == runs[0]["restore"]["digest"]
    proc = subprocess.run([args.bin/"emucap","compare-instruction-campaigns",args.output/"launch-1/partition.jsonl",
                           args.output/"launch-2/partition.jsonl"],capture_output=True,text=True)
    (args.output/"result.json").write_text(json.dumps(dict(independent=equal, restored=restored, runs=runs,
         comparison_status=proc.returncode, comparison=proc.stdout or proc.stderr),indent=2)+"\n")
    assert restored, "the saved guest register and timing trajectory changed after loading"
    assert equal == (proc.returncode == 0), "full-state equality and CLI comparison disagree"
    if args.synthetic or args.require_cold_equality or args.repeatable:
        assert equal, proc.stderr
