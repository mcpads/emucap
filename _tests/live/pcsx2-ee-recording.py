#!/usr/bin/env python3
"""Qualify EE decoder rows, scheduler fences, independent partitions and save restoration."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

from observation_speed import ROOT, Witness, free_port

sys.path.insert(0, str(ROOT / "_tests/live/mame"))
from neogeo_recording import campaign

OP = "ps2_ee_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]
ENTRY = 0x100000
LOOP = 0x81FC0  # pinned EE interpreter's event-yielding BIOS wait-loop address
WORDS = [0x14000001, 0x25290001, 0x54000001, 0x240A3333, 0x080207F0, 0x25080001]
LO = 0x1122334455667788
HI = 0xAABBCCDDEEFF0102


def fixture(path):
    # Use two PT_LOADs so the actual fetched loop contains a not-taken branch with slot,
    # an annulled branch-likely and a taken jump. A separate LQ seeds both GPR halves.
    init = struct.pack(
        "<5I", 0x3C0B0010, (0x1E << 26) | (11 << 21) | (12 << 16) | 0x100, 0x448C3800, 0x080207F0, 0
    )
    # Restore the original loop word before triggering one unmapped virtual opcode fetch.
    fault = struct.pack(
        "<9I", 0x3C1A0008, 0x375A1FC0, 0x3C0B1400, 0x356B0001, 0xAF4B0000, 0x3C0D4000, 0x01A00008, 0, 0
    )
    data = (init.ljust(0x40, b"\0") + fault).ljust(0x100, b"\0") + struct.pack("<2Q", LO, HI)
    loop = struct.pack("<6I", *WORDS)
    ident = b"\x7fELF\x01\x01\x01" + bytes(9)
    hdr = struct.pack("<16sHHIIIIIHHHHHH", ident, 2, 8, 1, ENTRY, 52, 0, 0x20924001, 52, 32, 2, 0, 0, 0)
    ph = lambda off, pc, n: struct.pack("<8I", 1, off, pc, pc, n, n, 7, 0x10)
    path.write_bytes(
        (hdr + ph(0x1000, ENTRY, len(data)) + ph(0x2000, LOOP, len(loop))).ljust(0x1000, b"\0")
        + data
        + bytes(0x1000 - len(data))
        + loop
    )


def inspect(cli, ref, generated):
    path = Path(ref["bundle_path"])
    verified = json.loads(
        subprocess.check_output(
            [cli, "verify-instruction-trace", path, "--manifest-sha256", ref["manifest_sha256"]]
        )
    )
    assert verified["producer_coverage"]["status"] == "native_ordinals" and ref["dropped"] == 0
    seen = set()
    count = 0
    delay = 0
    digest = hashlib.sha256()
    fences = []
    for part in sorted((path / "events").glob("*.ndjson")):
        for event in map(json.loads, part.open()):
            p = event["payload"]
            if event["class"] == FENCE:
                fences.append(dict(p, tick=event["clock"]["tick"]))
            if event["class"] != OP:
                continue
            tick = event["clock"]["tick"]
            assert p["ordinal"] == fences[0]["ordinal"] + count
            count += 1
            delay += p["delay_slot"]
            pc = p["pc"]
            if generated and LOOP <= pc < LOOP + 24:
                offset = (pc - LOOP) // 4
                assert (
                    offset != 3 and p["opcode"] == WORDS[offset] and p["delay_slot"] == (offset in (1, 5))
                ), (pc, p)
                assert (p["r12_lo"], p["r12_hi"], p["fpr7"]) == (LO, HI, LO & 0xFFFFFFFF)
                seen.add(offset)
            stable = {k: v for k, v in p.items() if k not in ("epoch", "ordinal")}
            digest.update(json.dumps([tick, stable], sort_keys=True, separators=(",", ":")).encode() + b"\n")
    assert fences[-1]["ordinal"] - fences[0]["ordinal"] == count
    if generated:
        assert seen == {0, 1, 2, 4, 5}, (count, seen)
    return dict(count=count, delay_slots=delay, fences=fences, dispatch_sha256=digest.hexdigest())


def run(a, d, frames):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(a.runtime_root / d.name if a.runtime_root else d / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCSX2_BIOS=str(a.bios),
        EMUCAP_PCSX2_EE_ENGINE="interpreter",
    )
    if a.binary:
        env["EMUCAP_PCSX2_BIN"] = str(a.binary)
    w = Witness(d, env)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call("launch_plan", dict(system="ps2", content_path=str(a.content)))
        if a.expect_unsupported_cue:
            assert not plan["ready_to_launch"]
            assert any("CUE track/index" in error for error in plan["launch_blockers"]), plan
            refused, failed = w.call_result("launch", dict(system="ps2", content_path=str(a.content)))
            assert failed and not refused["launched"] and "CUE track/index" in refused["reason"], refused
            (d / "result.json").write_text(json.dumps(dict(plan=plan, refused=refused), indent=2) + "\n")
            return
        assert plan["ready_to_launch"], plan
        launch = w.call("launch", {**plan["preferred_launcher"]["args"], "display": False, "sound": False})
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        w.speed({"mode": "unlimited"})
        status = w.call("status")
        classes = {x["id"] for x in status["recording_capability"]["event_classes"]}
        expected = set(CLASSES + ["ps2_ee_instruction_block"])
        if "external_save_alignment" in status["recording_capability"]["origins"]:
            expected.add("ps2_ee_save_fence")
        if status["recording_capability"].get("poll_replay") == "pcsx2_sio2_pad0_replay_v1":
            expected.update(("ps2_sio2_pad_response", "ps2_sio2_pad_fence"))
        assert classes == expected, (classes, expected)
        frame = status["recording"]["frame"]
        assert isinstance(frame, int) and frame < a.start_frame, (frame, a.start_frame)
        while frame < a.start_frame:
            n = min(60, a.start_frame - frame)
            w.call("step", dict(unit="frames", count=n))
            frame = w.call("status")["recording"]["frame"]
        revision = status["capability_revision"]

        def record(n, **kwargs):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=revision,
                    arguments=dict(
                        origin="next_frame_boundary",
                        frames=n,
                        event_classes=CLASSES,
                        output_root=str(d),
                        **kwargs,
                    ),
                ),
            )

        save = {"path": str(d / "origin.p2s")}
        if len(frames) > 1:
            w.call("save_state", save)
        refs = [record(n, limits={"max_host_ms": 120000}) for n in frames]
        if a.expect_native_overflow:
            ref = refs[0]
            manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())
            assert manifest["terminal"]["reason"] == "EE native dispatch buffer exhausted", ref
            assert ref["dropped"] > 1_120_384 and ref["integrity"] == "unverifiable", ref
            assert ref["final_execution_state"] == "frozen" and ref["events"] == 2, ref
            assert w.call("status")["recording"]["frame"] == a.start_frame + 1
            (d / "result.json").write_text(json.dumps(ref, indent=2) + "\n")
            return
        windows = [inspect(a.cli, r, a.generated) for r in refs]
        proof = campaign(a.cli, d, "campaign", refs)
        result = {"windows": windows, "proof": proof}
        if len(frames) > 1:
            w.call("load_state", save)
            restored = inspect(a.cli, record(1, limits={"max_host_ms": 120000}), a.generated)
            result["restored"] = restored
            assert restored["fences"][0]["epoch"] != windows[0]["fences"][0]["epoch"]
            result["restore_exact"] = restored["dispatch_sha256"] == windows[0]["dispatch_sha256"]
            (d / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            lost = record(1, limits={"max_events": 4, "max_host_ms": 120000})
            assert lost["dropped"] > 0
            result["bounded"] = lost
            if a.generated:
                w.call("load_state", save)
                # The guest handles TLB misses at the real vector while execution continues on the idle loop.
                for address, words in ((0, [0x3C1A0008, 0x375A1FC0, 0x03400008, 0]), (LOOP, [0x08040010])):
                    w.call(
                        "write_memory",
                        dict(
                            memory_type="ee",
                            address=address,
                            hex=struct.pack("<" + "I" * len(words), *words).hex(),
                        ),
                    )
                recovered = record(1, limits={"max_host_ms": 120000})
                inspect(a.cli, recovered, False)
                handler = 0
                for part in sorted((Path(recovered["bundle_path"]) / "events").glob("*.ndjson")):
                    for ev in map(json.loads, part.open()):
                        if ev["class"] != OP:
                            continue
                        row = ev["payload"]
                        assert row["pc"] != 0x40000000
                        if (
                            row["pc"] == 0x80000000
                            and row["cp0_8"] == 0x40000000
                            and (row["cp0_13"] >> 2) & 31 == 2
                        ):
                            handler += 1
                            assert not row["delay_slot"]
                assert handler == 1, handler
                result["fault"] = {
                    "cancelled_fetch": 0x40000000,
                    "observed_tlb_handler_entries": handler,
                    "recording": recovered,
                }
        (d / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        return result
    finally:
        try:
            if launch:
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--runtime-root", type=Path, help="short private directory for per-launch PINE socket paths")
    p.add_argument("--binary", type=Path)
    p.add_argument("--bios", type=Path, required=True)
    p.add_argument("--content", type=Path)
    expected = p.add_mutually_exclusive_group()
    expected.add_argument("--expect-unsupported-cue", action="store_true")
    expected.add_argument("--expect-native-overflow", action="store_true")
    p.add_argument("--start-frame", type=int, default=240)
    p.add_argument("--single", action="store_true")
    a = p.parse_args()
    a.output = a.output.resolve()
    a.output.mkdir(parents=True, exist_ok=False)
    if a.runtime_root:
        a.runtime_root = a.runtime_root.resolve()
        a.runtime_root.mkdir(mode=0o700, parents=True, exist_ok=False)
    a.bios = a.bios.resolve()
    a.generated = a.content is None
    if a.generated:
        a.content = a.output / "dispatch.elf"
        fixture(a.content)
    else:
        a.content = a.content.resolve()
    a.cli = ROOT / "target/release/emucap"
    if a.single or a.expect_unsupported_cue or a.expect_native_overflow:
        run(a, a.output / "launch-1", [1])
        return
    joined = run(a, a.output / "launch-2", [2])
    split = run(a, a.output / "launch-1", [1, 1])
    runs = [split, joined]
    comparison = json.loads(
        subprocess.check_output(
            [
                a.cli,
                "compare-instruction-campaigns",
                a.output / "launch-1/campaign.jsonl",
                a.output / "launch-2/campaign.jsonl",
            ]
        )
    )
    (a.output / "result.json").write_text(json.dumps(dict(runs=runs, comparison=comparison), indent=2) + "\n")
    assert split["restore_exact"], (split["restored"], split["windows"][0])


if __name__ == "__main__":
    main()
