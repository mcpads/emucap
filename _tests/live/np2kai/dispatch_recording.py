#!/usr/bin/env python3
"""Compare NP2kai decoder bytes, clock fences and initial writable-disk identity through MCP."""

import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from processor_clock import ROOT, Witness, fixture, free_port

sys.path.insert(0, str(ROOT / "_tests/live/mame"))
from neogeo_recording import campaign

OP = "pc98_np2kai_ia32_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def verify(cli, ref, code, modes):
    path = Path(ref["bundle_path"])
    receipt = json.loads(
        subprocess.check_output(
            [cli, "verify-instruction-trace", path, "--manifest-sha256", ref["manifest_sha256"]]
        )
    )
    assert receipt["producer_coverage"]["status"] == "native_ordinals" and not ref["dropped"]
    bits = set()
    hit = 0
    digest = hashlib.sha256()
    fences = []
    stable = hashlib.sha256()
    rep_totals = {}
    for member in sorted((path / "events").glob("*.ndjson")):
        for event in map(json.loads, member.open()):
            p = event["payload"]
            if event["class"] == FENCE:
                fences.append(dict(p, tick=event["clock"]["tick"]))
            if event["class"] != OP:
                continue
            data = bytes.fromhex(p["instruction_bytes"])
            mask = p["fetched_mask"]
            assert 0 < len(data) == p["byte_count"] <= 24 and mask & 1 and mask >> len(data) == 0
            assert p["pc"] == (p["cs_base"] + p["eip"]) & 0xFFFFFFFF
            assert p["ordinal"] == fences[0]["ordinal"] + hit
            offset = p["pc"] - 0x1FC00
            if code:
                assert 0 <= offset < len(code) and offset + len(data) <= len(code), (offset, data)
                for i, b in enumerate(data):
                    assert b == (code[offset + i] if mask & (1 << i) else 0)
            bits.add(p["operand_width"])
            bits.add(p["address_width"])
            if data == b"\x75\x00" and mask == 1:
                modes.add("decoder_skip")
            if p["outcome"] == 1 and p["rep_iterations"] > 0:
                modes.add("rep_yield")
            if p["rep_resume"]:
                modes.add("rep_resume")
            if p["outcome"] == 2 and p["exception_vector"] == 6 and data == b"\x0f\x0b":
                modes.add("ud2")
            if data.hex() == "266766c7849e3412000012345678":
                modes.add("prefixed_sib")
            if p["cr0"] & 1 and p["cs"] == 8 and data.endswith(bytes.fromhex("21436587")):
                modes.add("protected32")
            state = {k: v for k, v in p.items() if k not in ("epoch", "ordinal")}
            digest.update(
                json.dumps(
                    [event["frame"] - receipt["f_start"], event["clock"]["tick"] - fences[0]["tick"], state],
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode()
                + b"\n"
            )
            # Record exact archive identity separately. Native save restoration can
            # alter the scheduler budgets of individual REP iterations.
            if p["rep_prefix"] and p["rep_iterations"]:
                key = f"{p['pc']:x}/{p['instruction_bytes']}"
                rep_totals[key] = rep_totals.get(key, 0) + p["rep_iterations"]
            else:
                stable.update(
                    json.dumps(
                        [event["clock"]["tick"] - fences[0]["tick"], state],
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode()
                    + b"\n"
                )
            hit += 1
    assert (
        len(fences) == 2
        and fences[1]["ordinal"] - fences[0]["ordinal"] == hit == receipt["instruction_records"]
    )
    return dict(
        count=hit,
        sha256=digest.hexdigest(),
        non_rep_sha256=stable.hexdigest(),
        rep_iterations_by_pc=rep_totals,
        fences=fences,
        widths=sorted(bits),
        scope=[receipt["f_start"], receipt["f_end"]],
    )


def run(args, d, parts, disk, fw, code):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_NP2KAI_FIRMWARE=str(fw),
    )
    if args.core:
        env.update(EMUCAP_NP2KAI_CORE=str(args.core), EMUCAP_NP2KAI_BUILD_INFO=str(args.build_info))
    w = Witness(d, env, binary=args.bin / "emucap-mcp")
    launch = None
    modes = set()
    out = d / "bundles"
    out.mkdir()
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call(
            "launch",
            dict(
                **({"execution_profile": "repeatable"} if args.repeatable else {}),
                system="pc98",
                pc98_backend="np2kai",
                content_path=str(disk),
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        status = w.call("status")
        assert status["contracts"]["state"] == "validated"
        cap = status["recording_capability"]
        expected_classes = set(CLASSES)
        if "external_save_alignment" in cap["origins"]:
            assert args.repeatable
            expected_classes.add("pc98_np2kai_ia32_save_fence")
        if "launch_first_instruction" in cap["origins"]:
            assert args.repeatable
            expected_classes.add("pc98_np2kai_ia32_launch_fence")
            # Reset dispatch is optional, but a partial pair is never valid.
            if any(e["id"] == "pc98_np2kai_reset_dispatch_page" for e in cap["event_classes"]):
                expected_classes.update(("pc98_np2kai_reset_dispatch_page", "pc98_np2kai_reset_frame"))
        if cap.get("poll_replay") == "np2kai_opna_joy1_replay_v1":
            assert args.repeatable
            expected_classes.update(("np2kai_opna_joy_read", "np2kai_opna_joy_fence"))
        assert {i["id"] for i in cap["event_classes"]} == expected_classes
        repeated = status["recording_capability"].get("repeatability")
        if args.repeatable:
            assert repeated["profile"] == "np2kai_pc98_repeatable" and repeated["origins"] == [
                "next_frame_boundary"
            ]
        else:
            assert repeated is None
        revision = status["capability_revision"]
        w.speed({"mode": "unlimited"})

        def step(n):
            return w.call("step", {"unit": "frames", "count": n})

        def record(n, reject=False, **kw):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=revision,
                    arguments=dict(
                        require_repeatable=args.repeatable,
                        origin="next_frame_boundary",
                        frames=n,
                        event_classes=CLASSES,
                        output_root=str(out),
                        **kw,
                    ),
                ),
                error=reject,
            )

        step(args.start_frame - 1)
        save = {"path": str(d / "origin.state")}
        if len(parts) > 1:
            w.call("save_state", save)
        step(1)
        refs = [record(n) for n in parts]
        windows = [verify(args.cli, r, code, modes) for r in refs]
        proof = campaign(args.cli, d, "campaign", refs)
        assert proof["f_start"] == args.start_frame and proof["f_end"] == args.start_frame + sum(parts)
        assert proof["runtime"]["content"]["sha256"] == hashlib.sha256(disk.read_bytes()).hexdigest()
        assert (
            proof["runtime"]["firmware_manifest_sha256"]
            == status["emulator_identity"]["host_build"]["firmware_manifest_sha256"]
        )
        result = dict(windows=windows, proof=proof, modes=sorted(modes))
        if len(parts) > 1:
            w.call("load_state", save)
            step(1)
            restored = verify(args.cli, record(1), code, modes)
            # NP2kai resets its CPU work meter, while the frontend frame counter is continuous.
            assert restored["fences"][0]["epoch"] != windows[0]["fences"][0]["epoch"]
            result["restore_exact_dispatch"] = restored["sha256"] == windows[0]["sha256"]
            if code:
                assert result["restore_exact_dispatch"], (restored, windows[0])
                assert restored["non_rep_sha256"] == windows[0]["non_rep_sha256"]
                assert restored["rep_iterations_by_pc"] == windows[0]["rep_iterations_by_pc"]
            result["restored"] = restored
            if code:
                w.call("write_memory", {"memory_type": "ram", "address": 0x2FFF0, "hex": "01"})
                step(4)
                p = verify(args.cli, record(1), code, modes)
                assert "protected32" in modes
                result["protected"] = p
                w.call("load_state", save)
                w.call("write_memory", {"memory_type": "ram", "address": 0x2FFF0, "hex": "02"})
                step(16)
                idle = verify(args.cli, record(1), code, modes)
                assert idle["count"] == 0
                result["idle"] = idle
                w.call("load_state", save)
                step(1)
            bounded = record(1, limits={"max_events": 4})
            assert bounded["integrity"] != "complete" and bounded["cleanup"]["hooks"] == "released"
            refused = subprocess.run(
                [
                    args.cli,
                    "verify-instruction-trace",
                    bounded["bundle_path"],
                    "--manifest-sha256",
                    bounded["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert refused.returncode and b"did not complete its requested interval" in refused.stderr
            result["bounded"] = bounded
            changed = d / "remounted.hdi"
            data = bytearray(disk.read_bytes())
            data[-1] ^= 1
            changed.write_bytes(data)
            w.call("change_media", {"device": "hdd0", "path": str(changed)})
            rejected = record(1, True)
            assert "original managed HDI" in json.dumps(rejected) or "content identity" in json.dumps(
                rejected
            ), rejected
            result["changed_media_refusal"] = rejected
        result["modes"] = sorted(modes)
        if code and len(parts) > 1:
            assert {
                "prefixed_sib",
                "decoder_skip",
                "rep_yield",
                "rep_resume",
                "ud2",
                "protected32",
            } <= modes, modes
        return result
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def check_calendar_difference(output):
    """On the commercial window, compare every field and locate the BIOS clock read."""

    def rows(launch):
        index = output / f"launch-{launch}" / "campaign.jsonl"
        for ref in list(map(json.loads, index.open()))[1:]:
            for member in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
                with member.open() as source:
                    yield from (e for e in map(json.loads, source) if e["class"] == OP)

    prior = collections.deque(maxlen=5)
    first = None
    unequal = 0
    total = 0
    for a, b in zip(rows(1), rows(2), strict=True):
        total += 1
        assert a["frame"] == b["frame"] and a["clock"] == b["clock"]
        x, y = a["payload"], b["payload"]
        delta = {k for k in x if x[k] != y[k]}
        assert not delta or delta == {"eax"}, (x["ordinal"], delta)
        if delta:
            unequal += 1
            if first is None:
                # AH=0 INT 1Ch stores six BCD fields at ES:BX. Offset 5 is seconds.
                assert any(op == "cd1c" and ax & 0xFF00 == 0 for op, ax in prior)
                assert prior[-1][0] == "268a4705"
                first = dict(ordinal=x["ordinal"], pc=x["pc"], field="eax", first=x["eax"], second=y["eax"])
        prior.append((x["instruction_bytes"], x["eax"]))
    assert first is not None, "independent launches read the same RTC within this window"
    return dict(rows=total, differing_rows=unequal, differing_fields=["eax"], first_difference=first)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for k in ("output", "core", "build-info", "content", "firmware"):
        parser.add_argument("--" + k, type=Path, required=k == "output")
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--start-frame", type=int, default=502)
    parser.add_argument(
        "--expect-host-rtc-difference",
        action="store_true",
        help="commercial Madou window: require only EAX to differ after the BIOS calendar read",
    )
    parser.add_argument(
        "--repeatable", action="store_true", help="qualify the opt-in managed fixed RTC launch"
    )
    args = parser.parse_args()
    if args.repeatable and args.expect_host_rtc_difference:
        parser.error("host RTC difference applies only to the default launch")
    if args.expect_host_rtc_difference and not args.content:
        parser.error("host RTC comparison requires the commercial test media")
    for key, v in vars(args).items():
        if isinstance(v, Path):
            setattr(args, key, v.resolve())
    if bool(args.core) != bool(args.build_info) or bool(args.content) != bool(args.firmware):
        parser.error("core/build-info and content/firmware must be paired")
    args.output.mkdir(parents=True, exist_ok=False)
    code = None
    if args.content:
        disk, fw = args.content, args.firmware
    else:
        disk, fw = fixture(args.output)
        output = args.output / "guest.bin"
        subprocess.run(
            ["nasm", "-f", "bin", ROOT / "adapters/np2kai/tests/dispatch-fixture.asm", "-o", output],
            check=True,
        )
        code = output.read_bytes()
        with disk.open("r+b") as drive:
            drive.seek(4096)
            drive.write(code)
    args.cli = args.bin / "emucap"
    runs = []
    for i, parts in enumerate(([1, 1], [2]), 1):
        d = args.output / f"launch-{i}"
        r = run(args, d, parts, disk, fw, code)
        (d / "result.json").write_text(json.dumps(r, indent=2) + "\n")
        runs.append(r)
    checked = subprocess.run(
        [
            args.cli,
            "compare-instruction-campaigns",
            args.output / "launch-1/campaign.jsonl",
            args.output / "launch-2/campaign.jsonl",
        ],
        capture_output=True,
        text=True,
    )
    comparison = json.loads(checked.stdout) if checked.returncode == 0 else {"error": checked.stderr.strip()}
    if args.expect_host_rtc_difference:
        assert checked.returncode and "guest dispatch stream differs" in comparison["error"], comparison
        assert runs[0]["restore_exact_dispatch"]
        comparison["host_rtc_difference"] = check_calendar_difference(args.output)
    (args.output / "result.json").write_text(
        json.dumps(dict(runs=runs, comparison=comparison), indent=2) + "\n"
    )
    if checked.returncode and not args.expect_host_rtc_difference:
        raise SystemExit(comparison["error"])


if __name__ == "__main__":
    main()
