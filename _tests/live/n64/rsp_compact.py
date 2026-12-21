"""Compare both native CPU lanes in cold RSP task windows and exercise stock IPL3 to first render."""

import argparse
import hashlib
import shutil
import json
import os
import runpy
import struct
import subprocess
from pathlib import Path

from dispatch_recording import ROOT, Witness, campaign, free_port
from instruction_block import decoded_rows
from rsp_recording import BLOCK, OP, PARENT, TASK, TASK_FENCE

PACKED = "n64_rsp_instruction_block"


def capture(a, native, rom, name, classes, parts, limited=False):
    out = a.output / name
    out.mkdir()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(a.repo), EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_PORT=str(free_port()))
    for key in ("EMUCAP_M64P_ROOT", "EMUCAP_M64P_BIN", "EMUCAP_N64_RSP_LLE"):
        env.pop(key, None)
    if a.native:
        env.update(EMUCAP_M64P_ROOT=str(native), EMUCAP_M64P_BIN=str(a.bin / "emucap-mupen64plus"))
    w = Witness(out, env, a.bin / "emucap-mcp")
    session = None
    wins = []
    try:
        w.process.initialize()
        session = w.call("launch", dict(system="n64", execution_profile="rsp_lle_repeatable",
            content_path=str(rom), start_frozen=True, display=False, sound=False))
        assert Path(session["plugin_root"]).resolve() == native.resolve()
        status = w.call("status")
        assert {c["id"] for c in status["recording_capability"]["event_classes"]} >= set(classes)
        position = w.call("get_state", {})["rsp_position"]
        assert position["next_ordinal"] == position["lle_tasks"] == 0
        assert position["clock_domain"] == "mupen64plus.cxd4_dispatch_order"
        for i, frames in enumerate(parts):
            limits = {"max_host_ms": 120000}
            if limited:
                limits["max_events"] = 4
            ref = w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                arguments=dict(origin="next_frame_boundary" if i else "launch_first_instruction", frames=frames,
                    event_classes=classes, output_root=str(out), limits=limits)))
            check = subprocess.run([a.bin / "emucap", "verify-instruction-trace", ref["bundle_path"],
                "--manifest-sha256", ref["manifest_sha256"], *([] if i else ["--n64-launch-rom",rom])],
                capture_output=True, text=True)
            if limited:
                assert ref["integrity"] != "complete" and ref["dropped"] and check.returncode
                return dict(dropped=ref["dropped"])
            assert ref["integrity"] == "complete" and not ref["dropped"] and not check.returncode, (ref,check.stderr)
            receipt = json.loads(check.stdout)
            state = w.call("get_state", {})
            closing = state["rsp_position"]
            assert closing["epoch"] == position["epoch"]
            assert closing["next_ordinal"] - position["next_ordinal"] == receipt["instruction_records"]
            assert closing["lle_tasks"] - position["lle_tasks"] == receipt["rsp_task_records"]
            assert closing["gfx_tasks_bypassed"] == closing["audio_tasks_bypassed"] == 0
            assert state["last_dispatch"]["ordinal"] + 1 == receipt["rsp_r4300"]["end"]["next_ordinal"]
            position = closing
            wins.append(ref)
        return campaign(a.bin / "emucap", out, wins)
    finally:
        try:
            if session:
                w.call("stop",dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()


def tiny_lanes(index):
    rsp, cpu, tasks = [], [], []
    for ref in map(json.loads, index.read_text().splitlines()[1:]):
        for path in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
            for line in path.read_bytes().splitlines():
                e = json.loads(line)
                p = e["payload"]
                if e["class"] in (BLOCK, PACKED):
                    lane, cells = (cpu, 171) if e["class"] == BLOCK else (rsp, 178)
                    lane.extend((i,t,bytes(s)) for i,t,s in decoded_rows(e,cells))
                elif e["class"] == OP:
                    bank = struct.pack("<3I", p["pc"], p["opcode"], int(p["delay_slot"]))
                    for k in ("gpr_le","vectors_le","accumulator_le"):
                        bank += bytes.fromhex(p[k])
                    bank += struct.pack("<3I", p["vco"], p["vcc"], p["vce"])
                    rsp.append((p["ordinal"],e["clock"]["tick"],bank))
                elif e["class"] == TASK:
                    tasks.append(p)
    return rsp, cpu, tasks



def reject_changed_rsp(cli, root, field):
    ref = json.loads((root / "split/campaign.jsonl").read_text().splitlines()[1])
    source = Path(ref["bundle_path"])
    bundle = root / field / source.name
    shutil.copytree(source, bundle)
    manifest = bundle / "manifest.json"
    m = json.loads(manifest.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    path = bundle / member["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        e = json.loads(line)
        if field == "owner":
            if e["class"] != TASK:
                continue
            e["payload"]["r4300_opcode"] ^= 1
            expected = "RSP task owner differs from joint R4300 dispatch"
            lines[i] = json.dumps(e,separators=(",", ":")).encode() + b"\n"
            break
        if e["class"] != PACKED:
            continue
        raw = bytearray.fromhex(e["payload"]["block_hex"])
        if field == "power_on":
            raw[24 + 4 * 4] ^= 1  # GPR1, valid for later instructions
            expected = "repeatable power-on registers"
        else:
            assert raw[736] == 1  # first delta, one RSP dispatch
            raw[736] = 2
            expected = "tick differs from dispatch ordinal"
        e["payload"]["block_hex"] = raw.hex()
        lines[i] = json.dumps(e,separators=(",", ":")).encode() + b"\n"
        break
    else:
        raise AssertionError("missing packed RSP block")
    data = b"".join(lines)
    path.write_bytes(data)
    member.update(bytes=len(data),sha256=hashlib.sha256(data).hexdigest())
    m["counters"]["bytes"] = len(data)
    manifest.write_text(json.dumps(m,separators=(",", ":")))
    digest = hashlib.sha256(manifest.read_bytes()).hexdigest()
    checked = subprocess.run([cli,"verify-instruction-trace",bundle,"--manifest-sha256",digest],capture_output=True,text=True)
    assert checked.returncode and expected in checked.stderr, checked.stderr
    return checked.stderr.strip()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo",type=Path,default=ROOT)
    ap.add_argument("--bin",type=Path,default=ROOT/"target/release")
    ap.add_argument("--native",type=Path)
    ap.add_argument("--stock",action="store_true",help="compare the bundled stock ROM's first render across two cold launches")
    ap.add_argument("--output",type=Path,required=True)
    a = ap.parse_args()
    a.output = a.output.resolve()
    a.output.mkdir(exist_ok=False)
    lock = (a.repo/"adapters/mupen64plus/upstream.lock").read_text().splitlines()
    version = next(l.split("=",1)[1] for l in lock if l.startswith("M64P_VERSION="))
    native = a.native or a.repo/f"adapters/mupen64plus/work/mupen64plus-bundle-src-{version}/test"
    image, _ = runpy.run_path(str(ROOT/"_tests/live/n64/rsp-dispatch.py"))["fixture"](True)
    rom = a.output / "task.z64"
    rom.write_bytes(image)
    common = ["frame_boundary", PARENT, TASK, TASK_FENCE, BLOCK, "frame_completed"]
    result = {}
    for name, lane, parts in (("raw", OP, [2]), ("split", PACKED, [1,1]), ("whole", PACKED, [2])):
        r = capture(a,native,rom,name,[lane,*common],parts)
        assert (r["instruction_records"],r["joint_r4300_instructions"],r["rsp_task_records"]) == (40,67,4)
        result[name] = {k:r[k] for k in ("instruction_records","joint_r4300_instructions","rsp_task_records","chain_sha256")}
    assert tiny_lanes(a.output/"raw/campaign.jsonl") == tiny_lanes(a.output/"split/campaign.jsonl") == tiny_lanes(a.output/"whole/campaign.jsonl")
    subprocess.run([a.bin/"emucap","compare-instruction-campaigns",a.output/"split/campaign.jsonl",a.output/"whole/campaign.jsonl"],capture_output=True,check=True)
    result["rejections"] = {key:reject_changed_rsp(a.bin/"emucap", a.output, key) for key in ("power_on","tick")}
    result["limited"] = capture(a,native,rom,"limited",[PACKED,*common],[1],True)
    if a.stock:
        for name in ("stock", "stock-repeat"):
            r = capture(a, native, native/"m64p_test_rom.v64", name, [PACKED, *common], [1])
            counts = (r["instruction_records"], r["joint_r4300_instructions"], r["rsp_task_records"])
            assert counts == (1094627, 6875009, 1), (name, counts, r["rsp_r4300"])
            result[name] = {k:r[k] for k in ("instruction_records","joint_r4300_instructions","rsp_task_records","chain_sha256","rsp_r4300")}
        compared = subprocess.check_output([a.bin/"emucap", "compare-instruction-campaigns",
            a.output/"stock/campaign.jsonl", a.output/"stock-repeat/campaign.jsonl"])
        result["stock_dispatch_sha256"] = json.loads(compared)["dispatch_sha256"]
    (a.output/"result.json").write_text(json.dumps(result,indent=2)+"\n")


if __name__ == "__main__":
    main()
