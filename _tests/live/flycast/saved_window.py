#!/usr/bin/env python3
"""Calibrate a native SH-4 VBlank save, compare the uninterrupted field, and verify two restored partitions."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess

from dispatch_trace import ENTRY, FPSCR, WORDS, free_port, Witness, write_elf
from record_window import OP

FENCE = OP + "_fence"
SAVED = "dreamcast_sh4_save_fence"


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def cli(args, *options):
    return json.loads(subprocess.check_output([args.bin / "emucap", *options]))


@contextmanager
def launch(args, name, *, marked=True):
    folder = args.output / name
    folder.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(args.repo))
    for key in ("FLYCAST_APP", "EMUCAP_FLYCAST_BUILD_HOME", "EMUCAP_EMU_HOME", "EMUCAP_FLYCAST_CONFIG"):
        env.pop(key, None)
    if args.native:
        env.update(FLYCAST_APP=str(args.native), EMUCAP_EMU_HOME=str(folder / "home"))
    # The source and restore generations share only the witness output directory.
    env.setdefault("EMUCAP_EXPORT_ROOT", str(args.output.absolute()))
    env.setdefault("EMUCAP_MEMORY_IMPORT_ROOT", str(args.output.absolute()))
    w = Witness(folder, env, args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        options = dict(system="dc", content_path=str(args.media), sound=False, display=False)
        if marked:
            options["execution_profile"] = "instruction_recording"
        session = w.call("launch", options)
        launched_binary = Path(session["binary"]).resolve(strict=True)
        if args.native:
            assert launched_binary == args.native.resolve(strict=True)
        args.runtime_paths.add(str(launched_binary))
        assert len(args.runtime_paths) == 1, args.runtime_paths
        if marked:
            assert session["execution_profile"]["id"] == "flycast_sh4_instruction_recording", session
        else:
            assert not session.get("execution_profile"), session
        w.call("pause")
        revision = w.call("status")["capability_revision"]

        def debug(op, params, fail=False):
            return w.call("debug", dict(operation=op, arguments=params, known_capability_revision=revision), error=fail)

        if args.content:
            count = args.frame - w.call("status")["frame"] if name == "source" else 1
            while count > 0:
                batch = min(count, 10)
                assert w.call("step", dict(unit="frames", count=batch))["status"] == "completed"
                count -= batch
        else:
            bp = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu", start=ENTRY, end=ENTRY, pause_on_hit=True))
            assert w.call("step", dict(unit="frames", count=10))["status"] == "interrupted"
            bp_mark = folder / "unsafe.state"
            w.call("save_state", dict(path=str(bp_mark), mark_external_origin=True), error=True)
            assert not bp_mark.exists()
            w.call("poll_events")
            w.call("clear_breakpoint", {"id":bp["id"]})
            assert w.call("step", dict(unit="frames", count=1))["status"] == "completed"
        yield w, debug, folder
    finally:
        try:
            if session:
                w.call("stop", {"launch_id":session["launch_id"]})
        finally:
            w.process.close()


def packet(path):
    with path.open("rb") as f:
        magic = f.read(8)
        n, = struct.unpack("<I", f.read(4))
        return magic, json.loads(f.read(n)), f.read()


def forged_marker(path, marker, raw, key, value, magic):
    metadata = json.dumps({**marker, key:value}, separators=(",", ":")).encode()
    with path.open("xb") as stream:
        stream.write(magic + struct.pack("<I", len(metadata)) + metadata)
        stream.write(raw)


def capture(debug, folder, frames, declaration=None, fail=False):
    opts = dict(origin="external_save_alignment" if declaration else "next_frame_boundary",
                event_classes=["frame_boundary", OP, SAVED if declaration else FENCE, "frame_completed"],
                frames=frames, output_root=str(folder), limits={"max_host_ms":120000})
    if declaration:
        opts["save_start"] = declaration
    return debug("record_window", opts, fail)


def scan(args, ref):
    bundle = Path(ref["bundle_path"])
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    cli(args, "verify-instruction-trace", bundle, "--manifest-sha256", ref["manifest_sha256"])
    events = 0
    slots = [0,0,0]
    rte_sr_changes = 0
    digest = hashlib.sha256()
    for part in sorted((bundle / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] == OP:
                    payload = event["payload"]
                    slots[payload["slot_kind"]] += 1
                    if payload["slot_kind"] == 2 and payload["fetch_sr"] != payload["sr"]:
                        rte_sr_changes += 1
                    del payload["ordinal"], payload["epoch"]
                    digest.update(json.dumps([event["clock"]["tick"], payload], sort_keys=True, separators=(",", ":")).encode())
                    events += 1
    if args.dense:
        assert all(slots) and rte_sr_changes > 0
    return {"dispatches":events, "all_rows_sha256":digest.hexdigest(),
            "slots":slots,"rte_changed_fetch_sr":rte_sr_changes}


def index(args, folder, refs, frame, count):
    path = folder / "campaign.jsonl"
    entries = [dict(origin="external_save_alignment", f_start=frame, f_end=frame + count)]
    entries += [{k:r[k] for k in ("bundle_path","manifest_sha256")} for r in refs]
    path.write_text("".join(json.dumps(e) + "\n" for e in entries))
    cli(args, "verify-instruction-campaign", path)
    return path


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "output", "bin"):
        p.add_argument("--"+key, required=True, type=Path)
    p.add_argument("--native", type=Path, help="Override the installed Flycast for candidate qualification.")
    p.add_argument("--content", type=Path)
    p.add_argument("--dense", action="store_true")
    p.add_argument("--plain-only", action="store_true", help="Check the ordinary launch still records with the original fence.")
    p.add_argument("--frame", type=int, default=400)
    args = p.parse_args()
    args.runtime_paths = set()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    args.media = args.content or args.output / "guest.elf"
    if not args.content:
        code = struct.pack("<14H2I", *WORDS, ENTRY + 16, FPSCR) if args.dense else struct.pack("<3H", 0x001b,0xaffd,9)
        write_elf(args.media, code)
    if args.plain_only:
        with launch(args, "ordinary", marked=False) as (w, debug, folder):
            marked_path = folder / "not-advertised.state"
            w.call("save_state", dict(path=str(marked_path), mark_external_origin=True), error=True)
            assert not marked_path.exists()
            result = scan(args, capture(debug, folder, 1))
            runtime = Path(next(iter(args.runtime_paths)))
            result.update(binary=str(runtime), native_sha256=sha(runtime))
            (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        return
    pending, final = (args.output / name for name in ("pending.mark","final.mark"))
    with launch(args,"source") as (w,debug,folder):
        before = w.call("get_state")["state"]
        marked = w.call("save_state", dict(path=str(pending),mark_external_origin=True))
        assert w.call("get_state")["state"] == before and marked["status"] == "saved"
        debug("calibrate_saved_dispatch", dict(path=str(pending),output_path=str(final)), True)
        assert not final.exists()
        normal = capture(debug,folder,1)
        source = scan(args,normal)
        shutil.rmtree(normal["bundle_path"])
    pending_sha = sha(pending)
    magic, origin, original_raw = packet(pending)
    assert magic == b"DSHPND01" and sha(args.media) == origin["content_sha256"]
    if not args.content and not args.dense:
        with launch(args,"wrong-park") as (w,debug,folder):
            assert origin["source_park"] == "post_opcode"
            w.call("write_memory", dict(memory_type="ram", address=0x10000,
                                        hex=struct.pack("<3H",0x0009,0xaffd,0x0009).hex()))
            assert w.call("step", dict(unit="frames",count=2))["status"] == "completed"
            before = w.call("get_state")["state"]
            refusal = debug("calibrate_saved_dispatch", dict(path=str(pending),output_path=str(final)),True)
            assert "continuation mismatch" in json.dumps(refusal) and not final.exists()
            assert w.call("get_state")["state"] == before
    with launch(args,"calibrator") as (w,debug,folder):
        bad = folder / "altered.pending"
        forged_marker(bad, origin, original_raw, "state_sha256", "0" * 64, magic)
        before = w.call("get_state")["state"]
        debug("calibrate_saved_dispatch", dict(path=str(bad),output_path=str(final)),True)
        assert not final.exists() and w.call("get_state")["state"] == before
        calibration = debug("calibrate_saved_dispatch", dict(path=str(pending),output_path=str(final)))
        assert calibration["status"] == "calibrated" and calibration["final_frame"] == marked["saved_frame"] + 1
    magic, marker, raw = packet(final)
    assert magic == b"DCSHSA01" and raw == original_raw and sha(pending) == pending_sha
    assert {k:marker[k] for k in origin} == origin
    declaration = cli(args,"inspect-flycast-save",final)
    assert declaration["alignment"] == marker
    partitions = ([1],[1]) if (args.content or args.dense) else ([1,1],[2])
    campaigns, measures = [], []
    for i,partition in enumerate(partitions):
        with launch(args,"split" if i==0 else "whole") as (w,debug,folder):
            refs = [capture(debug,folder,frames,declaration if j==0 else None) for j,frames in enumerate(partition)]
            first = scan(args,refs[0])
            if partition[0]==1:
                assert source == first
            campaigns.append(index(args,folder,refs,marker["saved_frame"],sum(partition)))
            measures.append(first)
    comparison = cli(args,"compare-instruction-campaigns",*campaigns)
    if not args.content and not args.dense:
        with launch(args,"bad-anchor") as (w,debug,folder):
            bad = folder / "forged.mark"
            cells = bytearray.fromhex(marker["first_cells_le"])
            cells[-4] ^= 1  # Bit 0 of XF15 in the declared first dispatch.
            forged_marker(bad, marker, raw, "first_cells_le", cells.hex(), magic)
            forged = cli(args,"inspect-flycast-save",bad)
            rejected, failed = w.call_result("debug", dict(operation="record_window",
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=dict(origin="external_save_alignment",save_start=forged,frames=1,
                    event_classes=["frame_boundary", OP,SAVED,"frame_completed"],output_root=str(folder),
                    limits={"max_host_ms":120000})))
            assert failed or rejected.get("integrity") != "complete", rejected
            if rejected.get("bundle_path"):
                manifest = json.loads((Path(rejected["bundle_path"]) / "manifest.json").read_text())
                assert manifest["terminal"]["reason"] == "restored_first_dispatch_mismatch", manifest["terminal"]
                verify = subprocess.run([args.bin/"emucap","verify-instruction-trace",rejected["bundle_path"],
                    "--manifest-sha256",rejected["manifest_sha256"]],capture_output=True)
                assert verify.returncode != 0
            else:
                assert "restored_first_dispatch_mismatch" in json.dumps(rejected), rejected

    runtime = Path(next(iter(args.runtime_paths)))
    assert sha(runtime) == marker["binary_sha256"]
    (args.output/"result.json").write_text(json.dumps(dict(source=source,restored=measures,
        marker=marker,comparison=comparison,binary=str(runtime), native_sha256=sha(runtime)), indent=2)+"\n")


if __name__ == "__main__":
    main()
