#!/usr/bin/env python3
"""Qualify optional cxd4 RSP capture with a generated scalar/vector IMEM program."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import struct

from dispatch_recording import ROOT, Witness, campaign, free_port
from launch_first_instruction import reject_rehashed, reseal

OP = "n64_rsp_instruction"
FENCE = OP + "_fence"
LAUNCH_FENCE = "n64_rsp_launch_fence"
PARENT = "n64_rsp_r4300_fence"
BLOCK = "n64_r4300_instruction_block"
TASK = "n64_rsp_task"
TASK_FENCE = "n64_rsp_task_boundary"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def observe(a, rom, micro, name, partition, limited=False, default=False):
    out = a.output / name
    out.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    for key in ("EMUCAP_M64P_ROOT", "EMUCAP_M64P_BIN", "EMUCAP_N64_RSP_LLE"):
        env.pop(key, None)
    if a.native:
        env["EMUCAP_M64P_ROOT"] = str(a.native)
    w = Witness(out, env, a.bin / "emucap-mcp")
    cli = a.bin / "emucap"
    launch = None
    windows = []
    try:
        w.process.initialize()
        profile = "rsp_lle_repeatable" if a.repeatable else "rsp_lle"
        options = {} if default else {"execution_profile": profile}
        launch = w.call(
            "launch",
            dict(
                system="n64",
                content_path=str(rom),
                sound=False,
                display=False,
                start_frozen=True,
                **options
            ),
        )
        assert Path(launch["binary"]).resolve() == (a.bin / "emucap-mupen64plus").resolve()
        if a.native:
            native = a.native
        else:
            lock = (a.repo / "adapters/mupen64plus/upstream.lock").read_text().splitlines()
            version = next(line.split("=", 1)[1] for line in lock if line.startswith("M64P_VERSION="))
            native = a.repo / f"adapters/mupen64plus/work/mupen64plus-bundle-src-{version}/test"
        assert Path(launch["plugin_root"]).resolve() == native.resolve()
        status = w.call("status")
        classes = {c["id"] for c in status["recording_capability"]["event_classes"]}
        if default:
            assert OP not in classes and "n64_r4300_instruction" in classes
            return {"classes": sorted(classes)}
        expected = set(CLASSES) | ({LAUNCH_FENCE, PARENT} if a.repeatable else set())
        if a.tasks or TASK in classes:
            assert a.repeatable
            expected |= {TASK, TASK_FENCE}
        if a.joint or BLOCK in classes:
            expected.add(BLOCK)
        if "n64_rsp_instruction_block" in classes:
            assert TASK in classes and BLOCK in classes
            expected.add("n64_rsp_instruction_block")
        assert classes == expected, classes
        w.call("save_state", {"path": str(out / "unsupported.st")}, error=True)
        assert not (out / "unsupported.st").exists()
        if not a.repeatable:
            assert w.call("step", dict(unit="frames", count=1))["frame"] == 1
        for i_window, frames in enumerate(partition):
            cold = a.repeatable and i_window == 0
            fence = PARENT if a.parent_clock else (LAUNCH_FENCE if cold else FENCE)
            event_classes = [fence if c == FENCE else c for c in CLASSES]
            if a.tasks: event_classes += [TASK, TASK_FENCE]
            if a.joint: event_classes.append(BLOCK)
            limits = {"max_host_ms": 20000}
            if limited:
                limits["max_events"] = 4
            win = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin="launch_first_instruction" if cold else "next_frame_boundary",
                        frames=frames,
                        event_classes=event_classes,
                        output_root=str(out),
                        limits=limits,
                    ),
                ),
            )
            path = Path(win["bundle_path"])
            checked = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    path,
                    "--manifest-sha256",
                    win["manifest_sha256"],
                    *(["--n64-launch-rom", rom] if a.parent_clock and cold else []),
                ],
                capture_output=True,
                text=True,
            )
            if limited:
                assert win["integrity"] != "complete" and checked.returncode, win
                return win
            assert (
                win["integrity"] == "complete"
                and win["dropped"] == 0
                and not checked.returncode
            ), (win, checked.stderr)
            runtime = json.loads((path / "manifest.json").read_text())["runtime"]
            assert runtime["execution_profile"]["id"] == "mupen64plus_" + profile
            assert (
                runtime["content"]["sha256"]
                == hashlib.sha256(rom.read_bytes()).hexdigest()
            )
            assert len(runtime["runtime_components_sha256"]) == 64
            assert json.loads(checked.stdout)["instruction_records"] == (20 if a.tasks else 10) * frames
            samples = []
            for f in sorted((path / "events").glob("*.ndjson")):
                samples.extend(json.loads(line) for line in f.read_text().splitlines())
            rows = [s["payload"] for s in samples if s["class"] == OP]
            fences = [s["payload"] for s in samples if s["class"] == fence]
            assert fences[-1]["lle_tasks"] - fences[0]["lle_tasks"] == frames * (2 if a.tasks else 1)
            assert all(
                not f["gfx_bypasses"] and not f["audio_bypasses"] for f in fences
            )
            if a.joint:
                assert not status["recording_capability"].get("event_order")
                assert not json.loads((path / "manifest.json").read_text())["scope"].get("event_order")
                result = json.loads(checked.stdout)
                bounds = result["rsp_r4300"]
                count = bounds["end"]["next_ordinal"] - bounds["start"]["next_ordinal"]
                assert result["joint_r4300_instructions"] == count == sum(
                    e["payload"]["rows"] for e in samples if e["class"] == BLOCK
                )
                if cold and name == "split":
                    reject_rehashed(cli, out, win, op=TASK, error="RSP task owner", mutations=[
                        (key, "task") for key in ("r4300_status", "r4300_delay_slot", "r4300_opcode")
                    ])
            if a.parent_clock:
                pair = json.loads(checked.stdout)["rsp_r4300"]
                start, end = pair["start"], pair["end"]
                if cold:
                    assert start["next_ordinal"] == 0 and start["pc"] == 0xa4000040
                    assert start["opcode"] == int.from_bytes(rom.read_bytes()[0x40:0x44], "big")
                last = w.call("get_state")["last_dispatch"]
                assert (end["pc"], end["opcode"], end["epoch"], end["dispatch_tick"], end["next_ordinal"]) == (
                    last["pc"], last["opcode"], last["clock_epoch"], last["clock"]["value"], last["ordinal"] + 1,
                )
                assert end["count_tick"] >= end["dispatch_tick"]
                assert end["opcode"] == 0xad490010  # SW t1, 0x10(t2) clears SP HALT/BROKE.
            if a.tasks:
                task_rows = [e["payload"] for e in samples if e["class"] == TASK]
                assert len(task_rows) == json.loads(checked.stdout)["rsp_task_records"] == 2 * frames
                for i, task in enumerate(task_rows):
                    assert task["task_type"] == (2, 1)[i % 2]
                    assert task["r4300_opcode"] == 0xad490010 and task["r4300_delay_slot"] == 0
                    assert task["first_ordinal"] == rows[10*i]["ordinal"]
                    assert task["end_ordinal"] == rows[10*i+9]["ordinal"] + 1
                    if i % 2:
                        assert task["r4300_pc"] - task_rows[i-1]["r4300_pc"] == 20
                        assert task["r4300_ordinal"] - task_rows[i-1]["r4300_ordinal"] == 5
                if cold and name == "split":
                    reject_rehashed(cli, out, win, op=TASK, error="RSP", mutations=[
                        (key,"task") for key in ("epoch", "task", "first_ordinal", "end_ordinal", "r4300_physical")
                    ])
            for i, p in enumerate(rows):
                index = [0, 1, 2, 3, 4, 5, 6, 7, 9, 10][i % 10]
                assert (p["opcode"], p["pc"], p["delay_slot"]) == (
                    micro[index],
                    0x04001000 + 4 * index,
                    index == 7,
                )
                if index == 4:
                    assert (
                        int.from_bytes(bytes.fromhex(p["vectors_le"])[48:50], "little")
                        == 36
                    )
                if index == 5:
                    assert (
                        int.from_bytes(bytes.fromhex(p["gpr_le"])[8:12], "little") == 36
                    )
                if index == 10:
                    assert (
                        int.from_bytes(bytes.fromhex(p["gpr_le"])[16:20], "little")
                        == 85
                    )
            if cold:
                if name == "split":
                    reject_rehashed(cli, out, win, op=OP, fence=fence, error="RSP", mutations=[
                        ("lle_tasks", "open"), ("audio_bypasses", "close"), ("vcc", "first"),
                        ("gpr_le", "first"), ("vectors_le", "first"), ("accumulator_le", "first"),
                        *([("r4300_next_ordinal", "open"), ("r4300_count_tick", "open"), ("r4300_pc", "open"), ("r4300_epoch", "close")] if a.parent_clock else []),
                    ])
                assert rows[0]["ordinal"] == 0 and fences[0]["lle_tasks"] == 0
                for field in ["gpr_le", "vectors_le", "accumulator_le"]:
                    assert not any(bytes.fromhex(rows[0][field]))
                assert fences[-1]["lle_tasks"] == frames * (2 if a.tasks else 1)
                refused, failed = w.call_result("debug", dict(
                    operation="record_window", known_capability_revision=status["capability_revision"],
                    arguments=dict(origin="launch_first_instruction", frames=1, event_classes=event_classes, output_root=str(out))))
                assert failed or refused.get("integrity") == "failed", refused
            windows.append(win)
        return campaign(cli, out, windows)
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def reject_parent_seam(cli, split):
    index = split / "campaign.jsonl"
    header, first, second = map(json.loads, index.read_text().splitlines())
    target, digest = reseal(Path(second["bundle_path"]), split, OP, PARENT, "r4300_opcode", "open")
    checked = subprocess.run([cli, "verify-instruction-trace", target, "--manifest-sha256", digest],
                             capture_output=True, text=True, check=True)
    assert json.loads(checked.stdout)["rsp_r4300"]["start"]["opcode"] == (0xad490010 ^ 1)
    forged = split / "mismatched-parent.jsonl"
    second.update(bundle_path=str(target), manifest_sha256=digest)
    forged.write_text("".join(json.dumps(x) + "\n" for x in (header, first, second)))
    rejected = subprocess.run([cli, "verify-instruction-campaign", forged], capture_output=True, text=True)
    assert rejected.returncode and "seam mismatch" in rejected.stderr, rejected.stderr


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--output", required=True, type=Path)
    ap.add_argument("--bin", default=ROOT / "target/release", type=Path)
    ap.add_argument("--native", type=Path)
    ap.add_argument("--repo", default=ROOT, type=Path)
    ap.add_argument("--repeatable", action="store_true")
    ap.add_argument("--parent-clock", action="store_true", help="sample R4300 clock and decoded opcode at both RSP fences")
    ap.add_argument("--tasks", action="store_true", help="run audio and graphics microcode before each rendered park")
    ap.add_argument("--joint", action="store_true", help="include all R4300 dispatch states in the same RSP task capture")
    a = ap.parse_args()
    if a.joint:
        a.tasks = True
    if a.tasks:
        a.parent_clock = True
    if a.parent_clock:
        a.repeatable = True
    a.output.mkdir(parents=True, exist_ok=False)
    rom = a.output / "scalar-vector.z64"
    image, micro = runpy.run_path(
        str(ROOT / "_tests/live/n64/rsp-dispatch.py")
    )["fixture"](a.tasks)
    rom.write_bytes(image)
    evidence = {}
    for name, partition in [
        ("split", [1, 1]),
        ("whole", [2]),
        ("limited", [1]),
        ("default", []),
    ]:
        evidence[name] = observe(
            a,
            rom,
            micro,
            name,
            partition,
            limited=name == "limited",
            default=name == "default",
        )

    if a.tasks:
        assert evidence["whole"]["rsp_task_records"] == evidence["split"]["rsp_task_records"] == 4

    def rows(name):
        index = (a.output / name / "campaign.jsonl").read_text().splitlines()[1:]
        return [
            event["payload"]
            for line in index
            for path in sorted(
                (Path(json.loads(line)["bundle_path"]) / "events").glob("*.ndjson")
            )
            for event in map(json.loads, path.read_text().splitlines())
            if event["class"] == OP
        ]

    if a.parent_clock and not a.tasks:
        reject_parent_seam(a.bin / "emucap", a.output / "split")
    if a.joint:
        from compact_rows import decoded, reject_modified_first_block
        def r4300(name):
            entries = (a.output / name / "campaign.jsonl").read_text().splitlines()[1:]
            return decoded({"windows": [json.loads(entry) for entry in entries]})
        left_cpu, right_cpu = r4300("split"), r4300("whole")
        assert left_cpu == right_cpu and len(left_cpu) == 67
        for i, (ordinal, tick, state) in enumerate(left_cpu):
            pc, phys, opcode, slot = struct.unpack_from("<4I", state)
            offset = pc - 0xa4000000
            assert ordinal == i and tick == 2*i and 0x40 <= offset < 0x1000
            assert phys == 0x04000000 + offset and opcode == struct.unpack_from(">I", image, offset)[0]
        reject_modified_first_block(a.bin / "emucap", a.output,
            json.loads((a.output / "split/campaign.jsonl").read_text().splitlines()[1]))
        cli = a.bin / "emucap"
        index = a.output / "split/campaign.jsonl"
        second = json.loads(index.read_text().splitlines()[2])
        campaign_args = [cli, "measure-instruction-campaign", index, "--chain-sha256", evidence["split"]["chain_sha256"]]
        window_args = [cli, "measure-instruction-interval", second["bundle_path"], "--manifest-sha256", second["manifest_sha256"]]
        for args, cpu, begin, end, first, last, delta in [
            (campaign_args, "r4300", 49, 66, 49, 66, 34),
            (campaign_args, "rsp", 19, 20, 19, 20, 1),
            (window_args, "r4300", 0, 11, 55, 66, 22),
            (window_args, "rsp", 0, 19, 20, 39, 19),
        ]:
            sample = json.loads(subprocess.check_output([*args, "--cpu", cpu, "--start", str(begin), "--end", str(end)]))
            assert (sample["start"]["native_ordinal"], sample["end"]["native_ordinal"], sample["tick_delta"]) == (first, last, delta)
            assert sample["cpu"] == cpu and "cpu_cycle_delta" not in sample
        ambiguous = subprocess.run([*campaign_args, "--start", "0", "--end", "1"], capture_output=True, text=True)
        assert ambiguous.returncode and "requires --cpu" in ambiguous.stderr
    left, right = rows("split"), rows("whole")
    assert len(left) == len(right) == (40 if a.tasks else 20)
    keys = ("ordinal", "epoch", "pc", "opcode", "delay_slot")
    assert all(all(x[k] == y[k] for k in keys) for x, y in zip(left, right))
    compare = subprocess.run(
        [
            a.bin / "emucap",
            "compare-instruction-campaigns",
            a.output / "split/campaign.jsonl",
            a.output / "whole/campaign.jsonl",
        ],
        text=True,
        capture_output=True,
    )
    # cxd4 randomizes untouched power-on registers with srand(time(NULL)).
    # When both launches share that second the entire captured banks may also match.
    different = sorted({k for x, y in zip(left, right) for k in x if x[k] != y[k]})
    assert (compare.returncode == 0) == (not different)
    if a.repeatable:
        assert not different and compare.returncode == 0, (different, compare.stderr)
    if different:
        assert "guest dispatch stream differs" in compare.stderr and set(different) <= {
            "gpr_le",
            "vectors_le",
            "accumulator_le",
            "vco",
            "vcc",
            "vce",
        }
    evidence["cold_comparison"] = dict(
        dispatch_coordinates_match=True,
        strict_equal=not different,
        differing_fields=different,
        cli=compare.stderr.strip(),
    )
    (a.output / "result.json").write_text(json.dumps(evidence, indent=2) + "\n")


if __name__ == "__main__":
    main()
