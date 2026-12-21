#!/usr/bin/env python3
"""Replay individual port 0 USB control reports from a sealed Xbox VBlank on independent VMs."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from delayed_saved import generation
from instruction_count import ROOT, fixture
from saved_vblank import managed_window, step
from xid_forgery import verify as verify_resealed_reports


def cli(args, *command):
    return json.loads(subprocess.check_output([args.bin / "emucap", *command]))


def ram(w, address, length):
    return bytes.fromhex(w.call("read_memory", dict(memory_type="main", address=address, length=length))["hex"])


def capture(w, folder, frames, save=None, entries=None, refuse=False):
    args = dict(origin="external_save_alignment" if save else "next_frame_boundary",
                frames=frames, output_root=str(folder),
                limits=dict(max_host_ms=120000, max_bytes=64*1024**2, max_events=4096),
                event_classes=["frame_boundary", "xbox_x86_save_fence" if save else "xbox_x86_instruction_fence",
                               "xbox_x86_instruction_block", "xbox_xid_report", "xbox_xid_report_fence",
                               "frame_completed"])
    if save:
        args["save_start"] = save
    if entries is not None:
        args["poll_replay"] = dict(format="xbox_xid_port0_replay_v1", entries=entries)
    ref, error = w.call_result("debug", dict(known_capability_revision=w.call("status")["capability_revision"],
                                             operation="record_window", arguments=args))
    if refuse:
        assert error or ref["integrity"] != "complete", ref
        return
    assert not error and ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    return {k: ref[k] for k in ("bundle_path", "manifest_sha256")}


def report(index):
    controls = bytes((index*17 + i) % 256 for i in range(8)) + struct.pack("<4h", -1500+index, 13, 91, 1234-index)
    digital = (17 + index) & 255
    return dict(selector=20, controller_word=digital, xid_controls=list(controls)), bytes((0, 20, digital, 0)) + controls


def rows(args, ref):
    receipt = cli(args, "verify-controller-polls", ref["bundle_path"], "--manifest-sha256", ref["manifest_sha256"])
    pubs = []
    for chunk in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
        with chunk.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] == "xbox_xid_report":
                    pubs.append(event["payload"])
    assert receipt["polls"] == len(pubs)
    return pubs


def verify(args, root):
    fw, disc = fixture(root, args.hdd_template)
    (fw / "xemu_eeprom.bin").write_bytes(bytes(256))
    code = root / "guest.bin"
    subprocess.run(["nasm", "-DPIT_WAIT", "-f", "bin", Path(__file__).with_name("xid_control.asm"), "-o", code], check=True)
    path = root / "source.json"
    refs = []
    with generation(args, root / "origin", fw, disc) as w:
        step(w, "instructions", 4)
        w.call("write_memory", {"memory_type": "main", "address": 0x700, "hex": code.read_bytes().hex()})
        step(w, "frames", 3)
        assert int.from_bytes(ram(w, 0x5000, 4), "little") > 8, ram(w, 0x5000, 32).hex()
        assert ram(w, 0x3400, 20) == bytes([0,20]+[0]*18)
        saved = w.call("save_state", {"path": str(path)})["vblank"]
        original = managed_window(w, root, args.bin / "emucap", refs)
        assert original[1] > original[0]
    disk = Path(json.loads(path.read_bytes())["storage"]["hdd_path"])
    bundle, digest = refs[0]
    sealed = root / "sealed.json"
    sealed.write_text(json.dumps(cli(args, "seal-xbox-image-state", path, disk, "--source-window", bundle,
                                     "--manifest-sha256", digest)))
    decl = cli(args, "inspect-xbox-save", sealed)
    counts = []
    with generation(args, root / "observe", fw, disc, disk) as w:
        for i in range(2):
            pub = rows(args, capture(w, root, 1, decl if i == 0 else None))
            assert pub and all(not p["replayed"] and p["applied"] == p["native"] == "0014"+"00"*18 for p in pub)
            counts.append(len(pub))
    indexes = []
    rejected_edits = {}
    final = {}
    for tag, parts in (("split", (1,1)), ("whole", (2,))):
        folder = root / tag
        with generation(args, folder, fw, disc, disk) as w:
            captures = []
            frame = index = 0
            for duration in parts:
                count = sum(counts[frame:frame+duration])
                plan, expected = zip(*(report(i) for i in range(index, index+count)))
                ref = capture(w, folder, duration, None if frame else decl, plan)
                pub = rows(args, ref)
                if tag == "split" and frame == 0:
                    rejected_edits = verify_resealed_reports(args, folder, ref)
                assert [p["applied"] for p in pub] == [v.hex() for v in expected]
                assert all(p["replayed"] and (p["transfer"],p["length"]) == (0,20) for p in pub)
                assert ram(w, 0x3400, 20) == expected[-1]
                captures.append(ref)
                frame += duration
                index += count
            final[tag] = ram(w, 0x3400, 20).hex()
        campaign = folder / "campaign.jsonl"
        header = dict(origin="external_save_alignment", f_start=saved["frame"], f_end=saved["frame"]+2)
        campaign.write_text("".join(json.dumps(row)+"\n" for row in [header, *captures]))
        indexes.append(campaign)
    comparison = cli(args, "compare-instruction-campaigns", *indexes)
    with generation(args, root / "wrong-endpoint", fw, disc, disk) as w:
        entries = [dict(report(i)[0], selector=0x114) for i in range(counts[0])]
        capture(w, root, 1, decl, entries, refuse=True)
        assert ram(w, 0x3400, 20) == bytes([0,20]+[0]*18)
    return dict(reports_per_field=counts, guest_dma=final, comparison=comparison, rejected_edits=rejected_edits,
                refused_interrupt_plan_for_control_transfer=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--hdd-template", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-xid-campaign-") as tmp:
        result = verify(args, Path(tmp).resolve())
    args.output.write_text(json.dumps(result, indent=2)+"\n")
