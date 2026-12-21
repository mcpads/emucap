#!/usr/bin/env python3
"""Verify the joint dispatch stream, both CPU projections and a restored VBlank window."""

import argparse
import collections
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

from processor_clock import ROOT, Witness, cartridge, free_port
from instruction_stops import program

sys.path.insert(0, str(ROOT / "_tests/live/mame"))
from neogeo_recording import campaign


def generated_rom(path):
    spec = importlib.util.spec_from_file_location(
        "dual_dispatch", ROOT / "_tests/live/nds/dual-dispatch.py"
    )
    native = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(native)
    cartridge(path, [native.interrupt_program(0), native.interrupt_program(1)])


CPUS = ("arm9", "arm7")
META = {"ordinal", "epoch", "cpu_id", "local_ordinal", "global_ordinal", "cpu_tick"}


def inspect(cli, ref, view, rom, synthetic, dense=False):
    bundle = Path(ref["bundle_path"])
    receipt = json.loads(
        subprocess.check_output(
            [cli, "verify-instruction-trace", bundle, "--manifest-sha256", ref["manifest_sha256"]]
        )
    )
    assert receipt["producer_coverage"]["status"] == "native_ordinals"
    op = "nds_" + view + "_instruction"
    digests = [hashlib.sha256(), hashlib.sha256()]
    counts = [0, 0]
    matches = [0, 0]
    modes = [collections.Counter(), collections.Counter()]
    fences = []
    last_local = [None, None]
    last_tick = [None, None]
    last_global = None
    guest = [{}, {}]
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as events:
            for line in events:
                e = json.loads(line)
                if e["class"] not in (op, op + "_fence"):
                    continue
                p, tick = e["payload"], e["clock"]["tick"]
                if e["class"].endswith("_fence"):
                    fences.append(dict(p, tick=tick))
                    continue
                joint = view == "scheduler"
                cpu = p["cpu_id"] if joint else CPUS.index(view)
                local = p["local_ordinal"] if joint else p["ordinal"]
                glob = p["ordinal"] if joint else p["global_ordinal"]
                clk = p["cpu_tick"] if joint else tick
                assert last_global is None or (glob == last_global + 1 if joint else glob > last_global)
                assert last_local[cpu] is None or local == last_local[cpu] + 1
                assert last_tick[cpu] is None or clk >= last_tick[cpu]
                assert not joint or tick == glob
                last_global, last_local[cpu], last_tick[cpu] = glob, local, clk
                width, pc = p["width"], p["pc"]
                assert width == (2 if p["cpsr"] & 32 else 4) and pc % width == 0
                mode = p["cpsr"] & 31
                assert p["r15"] == (pc + 2 * width) & 0xFFFFFFFF
                bank = {16: "usr", 17: "fiq", 18: "irq", 19: "svc", 23: "abt", 27: "und", 31: "usr"}[mode]
                assert p["r13"] == p["r13_" + bank] and p["r14"] == p["r14_" + bank]
                assert p["spsr_valid"] == (bank != "usr")
                assert p["spsr"] == (p["spsr_" + bank] if p["spsr_valid"] else 0)
                modes[cpu][str(width) + ":" + bank] += 1
                off, _, dest, size = struct.unpack_from("<4I", rom, 0x20 + 16 * cpu)
                if dest <= pc and pc + width <= dest + size:
                    at = off + pc - dest
                    original = int.from_bytes(rom[at : at + width], "little")
                    if synthetic:
                        assert original == p["opcode"]
                        guest[cpu][pc - dest] = p
                    matches[cpu] += int(original == p["opcode"])
                payload = {k: v for k, v in p.items() if k not in META}
                opening = fences[0]
                core_start = opening[CPUS[cpu] + "_ordinal"] if joint else opening["ordinal"]
                global_start = opening["ordinal"] if joint else opening["global_ordinal"]
                digests[cpu].update(
                    json.dumps(
                        [
                            e["frame"] - receipt["f_start"],
                            clk,
                            local - core_start,
                            glob - global_start,
                            payload,
                        ],
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode()
                    + b"\n"
                )
                counts[cpu] += 1
    assert [f["closing"] for f in fences] == [False, True]
    assert fences[1]["ordinal"] - fences[0]["ordinal"] == sum(counts) == receipt["instruction_records"]
    if view == "scheduler":
        for cpu, name in enumerate(CPUS):
            assert counts[cpu] == fences[1][name + "_ordinal"] - fences[0][name + "_ordinal"]
    if dense:
        assert counts == [746_920, 373_460] and matches == counts
        assert all({key.split(":")[0] for key in mode} == {"2", "4"} for mode in modes)
    elif synthetic:
        for cpu in range(2):
            if counts[cpu]:
                bank = guest[cpu][0x40]
                assert bank["r8"] == bank["r8_fiq"] == 0x55 and bank["r8_usr"] == 0x88
                assert guest[cpu][0x48]["r6"] == guest[cpu][0x4C]["r6"] != 0xDE
                assert matches[cpu] > 0
    return dict(
        f_start=receipt["f_start"],
        f_end=receipt["f_end"],
        fences=fences,
        lane_sha256=[h.hexdigest() for h in digests],
        records=counts,
        cartridge_opcode_matches=matches,
        bank_modes=[dict(m) for m in modes],
    )


def execute(args, directory, partitions, rom):
    directory.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(directory / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    if args.binary:
        env["EMUCAP_DESMUME_BIN"] = str(args.binary)
    w = Witness(directory, env, args.mcp)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        request = dict(system="nds", content_path=str(args.content), display=False, sound=False)
        if args.fixed_rtc:
            request.update(start_frozen=True, execution_profile="nds_fixed_rtc")
        launch = w.call("launch", request)
        status = w.call("status")
        assert status["contracts"]["state"] == "validated"
        # The pinned scheduler supports both normal frames and restored saves.
        origins = {"next_frame_boundary", "external_save_alignment"}
        if args.fixed_rtc:
            origins.add("launch_first_instruction")
            start = status["launch_start"]
            assert status["state"] == "frozen" and start["controlled"] and start["global_ordinal"] == 0
            assert start["execution_profile"] == "nds_fixed_rtc"
            assert start["conditions_sha256"] == launch["execution_profile"]["conditions_sha256"]
        assert set(status["recording_capability"]["origins"]) == origins
        if status["state"] != "frozen":
            w.call("pause")
        if args.start_frame > 1:
            w.call("step", {"unit": "frames", "count": args.start_frame - 1})
        snapshot = directory / "origin.state"
        if len(partitions) > 1:
            w.call("save_state", {"path": str(snapshot)})

        def align(restore=False):
            if restore:
                w.call("load_state", {"path": str(snapshot)})
            assert w.call("step", {"unit": "frames", "count": 1})["status"] == "completed"

        align()
        output = directory / "bundles"
        output.mkdir()

        def record(view, n, **extra):
            op = "nds_" + view + "_instruction"
            # A two-frame retail window can exceed the dense fixture's event count.
            budget = 120_000 if args.dense or not args.generated else 30_000
            extra.setdefault("limits", {}).setdefault("max_host_ms", budget)
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary",
                        frames=n,
                        event_classes=["frame_boundary", op, op + "_fence", "frame_completed"],
                        output_root=str(output),
                        **extra,
                    ),
                ),
            )

        refs = [record("scheduler", n) for n in partitions]
        if args.dense:
            ref = refs[0]
            if ref.get("integrity") != "complete":
                raise AssertionError(f"dense window incomplete: {ref}")
            window = inspect(args.cli, ref, "scheduler", rom, True, dense=True)
            assert window["f_start"] == 1 and window["f_end"] == 2
            return dict(joint=[window], ref=ref)
        windows = [inspect(args.cli, r, "scheduler", rom, args.generated) for r in refs]
        proof = campaign(args.cli, directory, "campaign", refs)
        assert proof["f_start"] == args.start_frame and proof["f_end"] == args.start_frame + sum(partitions)
        runtime = proof["runtime"]
        host = status["emulator_identity"]["host_build"]
        assert runtime["emulator_build"] == host["binary_sha256"]
        assert runtime["emulator_patchset_sha256"] == host["patchset_sha256"]
        assert runtime["content"]["sha256"] == hashlib.sha256(rom).hexdigest()
        boot = dict(
            arm9_bios="internal",
            arm7_bios="internal",
            boot="direct",
            firmware="internal_default",
            binary_sha256=host["binary_sha256"],
        )
        if args.fixed_rtc:
            boot["rtc"] = "NRTC1"
        assert host["firmware_manifest"] == boot
        digest = hashlib.sha256(json.dumps(boot, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        assert runtime["firmware_manifest_sha256"] == host["firmware_manifest_sha256"] == digest
        out = dict(joint=windows, campaign=proof)
        if args.idle:
            assert all(item["records"] == [0, 0] for item in windows)
        if len(partitions) > 1:
            for view in ("scheduler", *CPUS):
                align(True)
                ref = record(view, 1)
                repeat = inspect(args.cli, ref, view, rom, args.generated)
                assert repeat["fences"][0]["epoch"] != windows[0]["fences"][0]["epoch"]
                for cpu in range(2):
                    if view in ("scheduler", CPUS[cpu]):
                        assert repeat["lane_sha256"][cpu] == windows[0]["lane_sha256"][cpu], (
                            view,
                            repeat,
                            windows[0],
                        )
                        assert repeat["records"][cpu] == windows[0]["records"][cpu]
                out[view + "_restored"] = repeat
            if args.idle:
                return out
            limited = record("scheduler", 1, limits={"max_events": 4})
            manifest = json.loads((Path(limited["bundle_path"]) / "manifest.json").read_text())
            assert (
                manifest["terminal"]["integrity"] != "complete" and manifest["cleanup"]["hooks"] == "released"
            )
            refused = subprocess.run(
                [
                    args.cli,
                    "verify-instruction-trace",
                    limited["bundle_path"],
                    "--manifest-sha256",
                    limited["manifest_sha256"],
                ],
                capture_output=True,
                text=True,
            )
            assert refused.returncode and "did not complete its requested interval" in refused.stderr, (
                refused.stderr
            )
            out["bounded_terminal"] = manifest["terminal"]
        return out
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("output", "binary", "content", "cli", "mcp"):
        default = (
            ROOT / "target/release" / ("emucap" if key == "cli" else "emucap-mcp")
            if key in ("cli", "mcp")
            else None
        )
        parser.add_argument("--" + key, type=Path, required=key == "output", default=default)
    parser.add_argument("--start-frame", type=int, default=1)
    parser.add_argument(
        "--fixed-rtc", action="store_true",
        help="Compare cold launches with a fixed RTC origin driven by DS scheduler ticks",
    )
    parser.add_argument(
        "--idle", action="store_true", help="generate two CPUs parked indefinitely by WFI / HALTCNT"
    )
    parser.add_argument(
        "--dense", action="store_true", help="one joint VBlank window on a dense dual ARM/Thumb loop"
    )
    args = parser.parse_args()
    if args.dense and (args.idle or args.content or args.start_frame != 1):
        parser.error("dense requires its generated dual-CPU program and the first VBlank")
    if args.start_frame < 1 or (args.idle and args.content):
        parser.error("start-frame must be positive and idle requires generated content")
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    args.generated = args.content is None
    if args.generated:
        args.content = args.output / "sparse.nds"
        if args.dense:
            args.content = args.output / "dense.nds"
            cartridge(args.content, [program(3), program(7)])
        elif args.idle:
            # No IE/IME enabled. Each CPU sleeps before the first VBlank.
            arm9 = struct.pack("<2I", 0xEE070F90, 0xEAFFFFFE)
            arm7 = struct.pack("<5I", 0xE59F4008, 0xE3A05080, 0xE5C45000, 0xEAFFFFFE, 0x04000301)
            cartridge(args.content, [arm9, arm7])
        else:
            generated_rom(args.content)
    rom = args.content.read_bytes()
    if args.dense:
        result = execute(args, args.output / "launch-1", [1], rom)
        (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        return
    runs = []
    for i, partitions in enumerate(([1, 1], [2]), 1):
        directory = args.output / f"launch-{i}"
        result = execute(args, directory, partitions, rom)
        (directory / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        runs.append(result)
    compare = json.loads(
        subprocess.check_output(
            [
                args.cli,
                "compare-instruction-campaigns",
                args.output / "launch-1/campaign.jsonl",
                args.output / "launch-2/campaign.jsonl",
            ]
        )
    )
    (args.output / "result.json").write_text(
        json.dumps(
            dict(content_sha256=hashlib.sha256(rom).hexdigest(), runs=runs, comparison=compare), indent=2
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
