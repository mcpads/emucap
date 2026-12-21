#!/usr/bin/env python3
"""Verify fetched Z80 instructions and independently fenced VDP frame windows."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from processor_clock import ROOT, Witness, free_port


DOMAIN = "openmsx.active_cpu_emutime"
OPCODE = "msx_z80_instruction"
FENCE = "msx_z80_instruction_fence"
CLASSES = ["frame_boundary", FENCE, OPCODE, "frame_completed"]
PROFILES = {"msx": "C-BIOS_MSX2+", "msx1": "Philips_VG_8020",
            "msx2": "Philips_NMS_8250", "msx2p": "Panasonic_FS-A1WSX"}
LOOP = 0x4050
HALT = 0x4080
CONTROL = 0xf337
# Use a nonzero alternate bank, known stack and interrupt state, and prefixed instructions.
SETUP = bytes.fromhex(
    "f3 31 00 ef af 08 01 34 12 11 78 56 21 bc 9a d9 "
    "01 22 11 11 44 33 21 66 55 dd 21 88 77 fd 21 aa 99 "
    "af ed 47 ed 46 32 37 f3 c3 50 40"
)
# Each item is one architectural instruction, including CB/ED/DD prefixes and operands.
LOOP_BYTES = ["af", "ed4f", "3e12", "3c", "47", "cb00", "dd7c", "ed44",
              "3a37f3", "b7", "c28040", "c35040"]
ADDRESSES = []
pc = LOOP
for encoded in LOOP_BYTES:
    ADDRESSES.append(pc)
    pc += len(bytes.fromhex(encoded))


def create_cartridge(path):
    data = bytearray(16384)
    data[:4] = b"AB\x10\x40"
    data[0x10:0x10+len(SETUP)] = SETUP
    body = bytes.fromhex("".join(LOOP_BYTES))
    data[LOOP-0x4000:LOOP-0x4000+len(body)] = body
    data[HALT-0x4000] = 0x76
    path.write_bytes(data)


def campaign(cli, output, label, results):
    rows = []
    frames = []
    for result in results:
        bundle = Path(result["bundle_path"])
        manifest = json.loads((bundle/"manifest.json").read_text())
        scope = manifest["scope"]
        frames.append((scope["f_start"], scope["f_end"]))
        rows.append({key: result[key] for key in ("bundle_path", "manifest_sha256")})
    index = output/(label+".jsonl")
    rows.insert(0, {"origin": "next_frame_boundary", "f_start": frames[0][0], "f_end": frames[-1][1]})
    index.write_text("".join(json.dumps(row)+"\n" for row in rows))
    return json.loads(subprocess.check_output([cli, "verify-instruction-campaign", index]))


def verify_instructions(rows, rom, step_ticks):
    index = {address: n for n, address in enumerate(ADDRESSES)}
    assert len(rows) >= len(ADDRESSES)*2
    for n, (tick, p) in enumerate(rows):
        pc = p["pc"]
        i = index[pc]
        assert p["opcode"] == rom[pc-0x4000], (pc, p)
        if n:
            prev_tick, prev = rows[n-1]
            assert tick - prev_tick == step_ticks[prev["pc"]], (prev["pc"], tick-prev_tick, step_ticks[prev["pc"]])
            assert pc == ADDRESSES[(index[prev["pc"]]+1) % len(ADDRESSES)]
        assert (p["de"], p["hl"], p["ix"], p["iy"], p["sp"]) == (0x3344, 0x5566, 0x7788, 0x99aa, 0xef00)
        assert (p["af2"], p["bc2"], p["de2"], p["hl2"]) == (0x44, 0x1234, 0x5678, 0x9abc)
        assert (p["i"], p["im"], int(p["iff1"]), int(p["iff2"])) == (0, 0, 0, 0)
        # LD R,A resets the refresh counter. Prefix fetches increment it separately.
        expected_r = (13, 14, 0, 1, 2, 3, 5, 7, 9, 10, 11, 12)[i]
        assert p["r"] == expected_r, (pc, expected_r, p)
        # In the steady loop NEG 77h gives A=89h and S/H/3/N/C, RLC 13h gives B=26h.
        expected_af = (0x44, 0x44, 0x44, 0x1244, 0x1300, 0x1300, 0x1320, 0x7720,
                       0x899b, 0x009b, 0x44, 0x44)[i]
        assert p["af"] == expected_af and p["bc"] == (0x1322 if i == 5 else 0x2622), (pc, p)


def normalized(rows, time_origin):
    digest = hashlib.sha256()
    for tick, p in rows:
        state = {k: v for k, v in p.items() if k not in ("epoch", "ordinal")}
        digest.update(json.dumps([tick-time_origin, state], sort_keys=True, separators=(",", ":")).encode()+b"\n")
    return digest.hexdigest()


def inspect(cli, run):
    bundle = Path(run["bundle_path"])
    receipt = json.loads(subprocess.check_output([cli, "verify-instruction-trace", bundle,
                                                  "--manifest-sha256", run["manifest_sha256"]]))
    records, fences = [], []
    for path in sorted((bundle/"events").glob("*.ndjson")):
        for line in path.read_text().splitlines():
            event = json.loads(line)
            if event["class"] not in (OPCODE, FENCE):
                continue
            assert event["clock"]["domain"] == DOMAIN
            payload, tick = event["payload"], event["clock"]["tick"]
            if event["class"] == FENCE:
                fences.append((payload, tick))
            else:
                assert fences and payload["ordinal"] == fences[0][0]["ordinal"] + len(records)
                records.append((tick, payload))
    assert [p["closing"] for p, _ in fences] == [False, True]
    (first, t0), (last, t1) = fences
    coverage = receipt["producer_coverage"]
    assert coverage["status"] == "native_ordinals" and coverage["cpu"] == "z80"
    assert (coverage["first_ordinal"], coverage["end_ordinal_exclusive"]) == (first["ordinal"], last["ordinal"])
    assert first["epoch"] == last["epoch"] and t0 < t1
    assert all(t0 <= tick <= t1 and p["epoch"] == first["epoch"] for tick, p in records)
    assert last["ordinal"]-first["ordinal"] == len(records) == receipt["instruction_records"]
    return records, (first["ordinal"], t0), (last["ordinal"], t1), first["epoch"]


def execute(system, firmware, out, rom, partitions, cli, prepare_only=False):
    out.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out/"home"),
               EMUCAP_REPO_ROOT=str(ROOT))
    if firmware:
        env["EMUCAP_OPENMSX_FIRMWARE"] = str(firmware)
    w = Witness(out, env)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system=system, content_path=str(rom), display=False, sound=False))
        assert launch["profile"]["machine"] == PROFILES[system], launch["profile"]
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        bp = w.call("set_breakpoint", dict(kind="exec", start=LOOP, end=LOOP, memory_type="memory", pause_on_hit=True))
        for _ in range(8):
            advance = w.call("step", dict(unit="frames", count=500))
            if advance.get("reason") == "breakpoint":
                break
        hit, = w.call("poll_events")["events"]
        assert hit["pc"] == LOOP
        w.call("clear_breakpoint", {"id": bp["id"]})
        # Measure the complete loop independently through the public instruction-step clock.
        step_ticks = {}
        for expected in ADDRESSES:
            before = w.call("get_state")
            assert before["state"]["PC"] == expected
            assert w.call("step", {"unit": "instructions", "count": 1})["status"] == "completed"
            after = w.call("get_state")
            delta = after["processor_observation"]["clock"]["value"] - before["processor_observation"]["clock"]["value"]
            assert delta > 0
            step_ticks[expected] = delta
        assert w.call("step", {"unit": "frames", "count": 1})["status"] == "completed"
        initial = w.call("get_state")
        assert initial["state"]["PC"] in ADDRESSES
        assert initial["state"]["IX"] == 0x7788 and initial["state"]["AF2"] == 0x44
        session, = (out/"home").rglob("session.json")
        session_metadata = json.loads(session.read_text())
        inventory = session_metadata["firmware"]
        media = session_metadata["media"]
        assert media["source_sha1"] == media["mounted_sha1"] == hashlib.sha1(rom.read_bytes()).hexdigest()
        assert bool(inventory) == (system != "msx")
        assert session_metadata["system"] == system and session_metadata["machine"] == PROFILES[system]
        summary = dict(profile=launch["profile"], launch_id=launch["launch_id"], firmware=inventory,
                       host_build=launch["host_build"], binary_sha256=hashlib.sha256(Path(launch["binary"]).read_bytes()).hexdigest(),
                       firmware_manifest_sha256=session_metadata["firmware_manifest_sha256"],
                       entry_tick=hit["processor_observation"]["clock"]["value"], start=initial, step_ticks=step_ticks)
        if prepare_only:
            return summary
        status = w.call("status")
        assert status["contracts"]["state"] == "validated", status["contracts"]
        firmware_identity = status["capability_notes"]["firmware_manifest_sha256"]
        if system == "msx":
            # C-BIOS is supplied by the managed openMSX app rather than the operator inventory.
            assert firmware_identity == "ac63f1ef07c5080005e64d012a3e086f099c84d0aea7a42d790d0869cb045e30"
        else:
            assert firmware_identity == summary["firmware_manifest_sha256"]
        summary["firmware_manifest_sha256"] = firmware_identity
        cap = status["recording_capability"]
        assert set(CLASSES) <= {e["id"] for e in cap["event_classes"]}
        supported = {event["id"] for event in cap["event_classes"]}
        expected_origins = {"next_frame_boundary"}
        if "msx_z80_reset_fence" in supported:
            expected_origins.add("reset_release")
        if cap.get("poll_replay") == "msx_psg_poll_replay_v1":
            assert set(cap["poll_replay_origins"]) == {"external_save_alignment", "next_frame_boundary"}
            expected_origins.add("external_save_alignment")
        assert set(cap["origins"]) == expected_origins
        bundles = out/"bundles"
        bundles.mkdir()
        def record(frames, reject=False, **options):
            options.setdefault("limits", {}).setdefault("max_host_ms", 30_000)
            return w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                          arguments=dict(frames=frames, origin="next_frame_boundary", event_classes=CLASSES,
                                         output_root=str(bundles), **options)), error=reject)
        snapshot = out/"frame.state"
        w.call("save_state", {"path": str(snapshot)})
        assert w.call("step", {"unit": "frames", "count": 1})["status"] == "completed"
        attempts = [record(n) for n in partitions]
        verified = [inspect(cli, run) for run in attempts]
        for left, right in zip(verified, verified[1:]):
            assert left[2:] == (right[1], right[3])
        run_rows = [row for rows, *_ in verified for row in rows]
        verify_instructions(run_rows, rom.read_bytes(), step_ticks)
        receipt = campaign(cli, out, "partition", attempts)
        assert receipt["instruction_records"] == len(run_rows)
        assert receipt["runtime"].get("firmware_manifest_sha256") == summary["firmware_manifest_sha256"]
        summary.update(partition=partitions, count=len(run_rows), digest=normalized(run_rows, verified[0][1][1]),
                       opening=verified[0][1], closing=verified[-1][2], campaign=receipt)
        if len(partitions) == 2:
            w.call("load_state", {"path": str(snapshot)})
            restored = w.call("get_state")
            assert restored["state"] == initial["state"]
            assert restored["processor_observation"]["clock_epoch"] != initial["processor_observation"]["clock_epoch"]
            assert w.call("step", {"unit": "frames", "count": 1})["status"] == "completed"
            replay = record(sum(partitions))
            replay_campaign = campaign(cli, out, "restore", [replay])
            assert (replay_campaign["f_start"], replay_campaign["f_end"]) == (receipt["f_start"], receipt["f_end"])
            rows, first, last, epoch = inspect(cli, replay)
            assert epoch != verified[0][3]
            assert normalized(rows, first[1]) == summary["digest"] and len(rows) == len(run_rows)
            summary["restore"] = dict(opening=first, closing=last, epoch=epoch, frames=[replay_campaign["f_start"], replay_campaign["f_end"]])
            filtered = record(1, reject=True, event_filters=[{"event_class": OPCODE, "terms": [
                {"kind": "u64_range", "path": "pc", "start": LOOP, "length": 1}]}])
            assert "filter" in json.dumps(filtered).lower(), filtered
            partial = record(1, limits={"max_events": 4})
            partial_manifest = json.loads((Path(partial["bundle_path"])/"manifest.json").read_text())
            terminal = partial_manifest["terminal"]
            assert terminal["integrity"] in ("lossy", "unverifiable") and terminal["execution_outcome"] == "loss_detected"
            assert terminal["final_execution_state"] == "frozen" and partial_manifest["cleanup"]["hooks"] == "released"
            assert "limit reached" in terminal["reason"]
            assert partial_manifest["loss"]["truncated"] and partial_manifest["loss"]["dropped"] > 0
            rejected = subprocess.run([cli, "verify-instruction-trace", partial["bundle_path"],
                                       "--manifest-sha256", partial["manifest_sha256"]], capture_output=True)
            assert rejected.returncode, partial
            summary["bounded_terminal"] = dict(terminal=terminal, loss=partial_manifest["loss"])
            w.call("write_memory", {"memory_type": "memory", "address": CONTROL, "hex": "01"})
            assert w.call("step", {"unit": "frames", "count": 2})["status"] == "completed"
            idle = record(1)
            idle_rows, first, last, _ = inspect(cli, idle)
            assert not idle_rows and first[0] == last[0] and first[1] < last[1]
            summary["halt"] = dict(opening=first, closing=last)
        return summary
    finally:
        try:
            if launch:
                assert w.call("stop", {"launch_id": launch["launch_id"]})["stopped"]
        finally:
            w.process.close()


def verify(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out/"dispatch.rom"
    create_cartridge(rom)
    runs = []
    for i, parts in enumerate(([1, 1], [2])):
        run = execute(args.system, args.firmware, out/f"launch-{i+1}", rom, parts, args.cli, args.prepare_only)
        (out/f"launch-{i+1}"/"result.json").write_text(json.dumps(run, indent=2)+"\n")
        runs.append(run)
    a, b = runs
    assert a["launch_id"] != b["launch_id"] and a["firmware"] == b["firmware"]
    summary = dict(profile=PROFILES[args.system], cartridge_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
                   runs=runs)
    if not args.prepare_only:
        summary["cold_comparison"] = {k: a[k] == b[k] for k in ("digest", "count", "opening", "closing")}
        comparison = subprocess.run([args.cli, "compare-instruction-campaigns", out/"launch-1/partition.jsonl",
                                     out/"launch-2/partition.jsonl"], capture_output=True, text=True)
        if comparison.returncode:
            summary["campaign_comparison"] = {"verified": False, "reason": comparison.stderr.strip()}
        else:
            summary["campaign_comparison"] = {"verified": True, "receipt": json.loads(comparison.stdout)}
        summary["cold_comparison"]["native_frame_scope"] = (
            (a["campaign"]["f_start"], a["campaign"]["f_end"]) == (b["campaign"]["f_start"], b["campaign"]["f_end"]))
    (out/"result.json").write_text(json.dumps(summary, indent=2)+"\n")
    if not args.prepare_only:
        assert all(summary["cold_comparison"].values()), summary["cold_comparison"]
        assert summary["campaign_comparison"]["verified"], summary["campaign_comparison"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", required=True, choices=PROFILES)
    parser.add_argument("--firmware", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--cli", type=Path, default=ROOT/"target/release/emucap")
    parser.add_argument("--prepare-only", action="store_true", help="qualify the cartridge and BIOS breakpoint without recording")
    verify(parser.parse_args())
