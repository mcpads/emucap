#!/usr/bin/env python3
"""Verify R4300 rendered-callback recording through the managed public capture and CLI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, core_binary, free_port

OP = "n64_r4300_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def campaign(cli, out, runs):
    manifest = [
        json.loads((Path(r["bundle_path"]) / "manifest.json").read_text()) for r in runs
    ]
    rows = [
        dict(
            origin=manifest[0]["scope"]["origin"],
            f_start=manifest[0]["scope"]["f_start"],
            f_end=manifest[-1]["scope"]["f_end"],
        )
    ]
    rows.extend({k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in runs)
    index = out / "campaign.jsonl"
    index.write_text("".join(json.dumps(row) + "\n" for row in rows))
    return json.loads(
        subprocess.check_output([cli, "verify-instruction-campaign", index])
    )


def install(w, fixture):
    class Rdram:
        def DebugMemRead32(self, pc):
            data = w.call(
                "read_memory",
                dict(memory_type="rdram", address=pc & 0x1FFFFFFF, length=4),
            )
            return int(data["hex"], 16)

        def DebugMemWrite32(self, pc, word):
            w.call(
                "write_memory",
                dict(memory_type="rdram", address=pc & 0x1FFFFFFF, hex=f"{word:08x}"),
            )

    return fixture["inject_register_fixture"](Rdram())


def inspect(cli, entry, words, fixture):
    path = Path(entry["bundle_path"])
    proof = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                entry["manifest_sha256"],
            ]
        )
    )
    assert proof["producer_coverage"]["status"] == "native_ordinals", proof
    manifest = json.loads((path / "manifest.json").read_text())
    assert manifest["terminal"]["integrity"] == "complete"
    assert manifest["terminal"]["final_execution_state"] == "frozen"
    assert manifest["cleanup"]["hooks"] == manifest["cleanup"]["sink"] == "released"
    base = fixture["FIXTURE_BASE"]
    count = delay = 0
    rows = []
    samples = []
    for member in sorted((path / "events").glob("*.ndjson")):
        with member.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] != OP:
                    continue
                p = event["payload"]
                assert event["clock"]["domain"] == "mupen64plus.interpreter_count"
                assert (
                    p["r0"] == 0 and p["pc"] % 4 == 0 and p["physical_address"] % 4 == 0
                )
                if (p["pc"] >> 29) in (4, 5):
                    assert p["physical_address"] == p["pc"] & 0x1FFFFFFF
                count += 1
                delay += p["delay_slot"]
                if (
                    len(samples) < 4
                    and not words
                    and p["physical_address"] < 8 * 1024 * 1024
                    and p["opcode"]
                ):
                    samples.append(
                        dict(address=p["physical_address"], opcode=p["opcode"])
                    )
                if words and base <= p["pc"] < base + len(words) * 4:
                    rows.append(
                        tuple(
                            [
                                p["ordinal"],
                                event["clock"]["tick"],
                                p["pc"],
                                p["physical_address"],
                                p["opcode"],
                                p["delay_slot"],
                            ]
                            + [p[f"r{i}"] for i in range(32)]
                            + [p["hi"], p["lo"]]
                            + [p[f"cp0_{i}"] for i in range(32)]
                            + [p[f"f{i}"] for i in range(32)]
                            + [p["fcr0"], p["fcr31"], p["llbit"]]
                        )
                    )
    return dict(
        count=count,
        delay_slots=delay,
        scope=manifest["scope"],
        samples=samples,
        synthetic=fixture["check_register_fixture"](rows, words) if rows else None,
    )


def launch(args, d, frames):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_M64P_ROOT=str(args.native),
        EMUCAP_M64P_BIN=str(core_binary(args.bin, "emucap-mupen64plus")),
        EMUCAP_PORT=str(free_port()),
    )
    if args.default_launcher:
        env.pop("EMUCAP_M64P_ROOT", None)
        env.pop("EMUCAP_M64P_BIN", None)
    w = Witness(d, env, core_binary(args.bin, "emucap-mcp"))
    session = None
    fixture = runpy.run_path(
        str(ROOT / "_tests/live/n64/rendered-dispatch.py")
    )
    try:
        w.process.initialize()
        # Cold equality of a retail title requires the pinned interrupt
        # schedule. A frozen launch by itself still permits PI/SI jitter.
        profile = "instruction_recording" if args.repeatable else None
        session = w.launch_frozen("n64", args.rom, execution_profile=profile)
        if profile:
            assert session["execution_profile"]["id"] == "mupen64plus_" + profile

        status = w.call("status")
        assert status["runtime_instance"]["launch_id"] == session["launch_id"]
        if profile:
            components = status["emulator_identity"]["host_build"]["runtime_components"]
            assert components["save_storage"] == "empty_generation"
            assert components["randomize_pi_si_interrupt"] is False
            assert components["mempak_seed"] == 0
        assert status["frame"] == 0, "dispatch campaigns require the launch gate"
        assert (
            status["contracts"]["state"] == "validated" and status["state"] == "frozen"
        ), list(status)
        assert set(CLASSES) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }
        # Cross the initial render gate before aligning both campaigns. A
        # pause after startup may already have skipped different VI callbacks.
        aligned = w.call("step", {"unit": "frames", "count": 1})["frame"]
        assert aligned <= args.start_frame, aligned
        if aligned < args.start_frame:
            aligned = w.call(
                "step", {"unit": "frames", "count": args.start_frame - aligned}
            )["frame"]
        assert aligned == args.start_frame
        words = install(w, fixture) if args.synthetic else []
        output = d / "bundles"
        output.mkdir()

        def record(n, **options):
            if not args.synthetic:
                # A rendered cartridge frame can contain hundreds of thousands
                # of scalar rows. Keep the adapter's negotiated event and byte caps.
                options.setdefault("limits", {}).setdefault(
                    "max_host_ms", min(120_000, status["recording_capability"]["limits"]["max_host_ms"])
                )
            details = dict(
                frames=n,
                origin="next_frame_boundary",
                event_classes=CLASSES,
                output_root=str(output),
                **options,
            )
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    arguments=details,
                    known_capability_revision=status["capability_revision"],
                ),
            )

        pinned = json.loads(
            (args.native / "emucap-mupen64plus-build.json").read_text()
        )["data_sha256"]
        (private_ini,) = tuple((d / "home").rglob("shared-data/RiceVideoLinux.ini"))
        private = private_ini.parent
        assert private.resolve() != args.native.resolve()
        assert {
            k: hashlib.sha256((private / k).read_bytes()).hexdigest() for k in pinned
        } == pinned
        runs = []
        results = []
        for n in frames:
            entry = record(n)
            runs.append(entry)
            result = inspect(args.bin / "emucap", entry, words, fixture)
            for sample in result["samples"]:
                read = w.call(
                    "read_memory",
                    dict(memory_type="rdram", address=sample["address"], length=4),
                )
                assert int(read["hex"], 16) == sample["opcode"], sample
            results.append(result)
        proof = campaign(args.bin / "emucap", d, runs)
        if profile:
            assert proof["runtime"]["execution_profile"] == session["execution_profile"]
        assert (
            proof["runtime"]["content"]["sha256"]
            == hashlib.sha256(args.rom.read_bytes()).hexdigest()
        )
        assert all(
            proof["runtime"].get(k)
            for k in (
                "emulator_build",
                "emulator_upstream_revision",
                "emulator_patchset_sha256",
                "runtime_components_sha256",
            )
        )
        assert sum(r["delay_slots"] for r in results) > 0
        if words:
            assert any(r["synthetic"] for r in results), results
        loss = None
        if len(frames) > 1:
            short = record(1, limits={"max_events": 4})
            m = json.loads((Path(short["bundle_path"]) / "manifest.json").read_text())
            assert (
                m["terminal"]["integrity"] == "unverifiable"
                and m["terminal"]["execution_outcome"] == "loss_detected"
                and m["cleanup"]["hooks"] == "released"
                and m["loss"]["dropped"] > 0
            ), m
            rejected = subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    short["bundle_path"],
                    "--manifest-sha256",
                    short["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert rejected.returncode
            loss = m["loss"]
        return dict(
            campaign=proof,
            windows=results,
            loss=loss,
            generation_shared_data=private.name,
            pinned_data=pinned,
        )
    finally:
        try:
            if session:
                w.call("stop", {"launch_id": session["launch_id"]})
                pinned = json.loads(
                    (args.native / "emucap-mupen64plus-build.json").read_text()
                )["data_sha256"]
                assert {
                    k: hashlib.sha256((args.native / k).read_bytes()).hexdigest()
                    for k in pinned
                } == pinned
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native", type=Path, required=True)
    p.add_argument("--rom", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--synthetic", action="store_true")
    p.add_argument("--start-frame", type=int, default=64)
    p.add_argument(
        "--repeatable", action="store_true",
        help="Use RSP HLE with fixed PI/SI timing for cold retail comparisons",
    )
    p.add_argument(
        "--default-launcher",
        action="store_true",
        help="Exercise default discovery without binary or plugin-root overrides",
    )
    args = p.parse_args()
    args.rom = args.rom or args.native / "m64p_test_rom.v64"
    args.output.mkdir(parents=True)
    runs = []
    for i, frames in enumerate(([1, 1], [2]), start=1):
        d = args.output / f"launch-{i}"
        runs.append(launch(args, d, frames))
        (d / "result.json").write_text(json.dumps(runs[-1], indent=2) + "\n")
    compared = json.loads(
        subprocess.check_output(
            [
                args.bin / "emucap",
                "compare-instruction-campaigns",
                args.output / "launch-1/campaign.jsonl",
                args.output / "launch-2/campaign.jsonl",
            ]
        )
    )
    (args.output / "result.json").write_text(
        json.dumps(dict(runs=runs, comparison=compared), indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
