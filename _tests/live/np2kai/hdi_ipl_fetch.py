#!/usr/bin/env python3
"""Check both hard-disk bootstrap sectors, real decoder masks and guest RAM edits."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from processor_clock import fixture

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port, warmup

START = 0x1FC00


def generated(out):
    disk, fw = fixture(out)
    image = bytearray(disk.read_bytes())
    # Modify the skipped JNZ displacement in RAM, and modify an executed STC to CLC.
    code = bytes.fromhex("2e c6 06 09 00 7f 31 c0 75 00 2e c6 06 10 00 f8 f9 e9 ec 02")
    image[4096 : 4096 + len(code)] = code
    # Cross into the second 512-byte disk sector, then branch back to the start.
    image[4096 + 0x300 : 4096 + 0x309] = bytes.fromhex("66 b8 78 56 34 12 e9 f7 fc")
    disk.write_bytes(image)
    return disk, fw


def run(args, path, disk, fw, stock):
    path.mkdir()
    out = path / "bundles"
    out.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(path / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_NP2KAI_FIRMWARE=str(fw.resolve()),
    )
    for k in ("EMUCAP_NP2KAI_CORE", "EMUCAP_NP2KAI_BUILD_INFO"):
        env.pop(k, None)
    w = Witness(path, env, args.server)
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="pc98",
                pc98_backend="np2kai",
                content_path=str(disk),
                execution_profile="repeatable",
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        retail_boot = None
        if stock:
            breakpoint = w.call(
                "set_breakpoint",
                dict(
                    kind="exec",
                    memory_type="cpu",
                    start=START,
                    end=START,
                    pause_on_hit=True,
                ),
            )
            while True:
                stepped = w.call("step", dict(unit="frames", count=60))
                if stepped.get("reason") == "breakpoint":
                    break
                assert (
                    stepped["status"] == "completed" and stepped["frame"] <= args.frame
                ), stepped
            assert stepped["frame"] == args.frame - 1
            before = w.call("get_state")["processor_observation"]
            with disk.open("rb") as source:
                source.seek(8)
                header = int.from_bytes(source.read(4), "little")
                source.seek(header)
                original = source.read(1024)
            actual = bytes.fromhex(
                w.call(
                    "read_memory", dict(memory_type="ram", address=START, length=1024)
                )["hex"]
            )
            assert actual == original and actual[0] == 0xEB and before["pc"] == START
            w.call("clear_breakpoint", dict(id=breakpoint["id"]))
            w.call("step", dict(unit="instructions", count=1))
            after = w.call("get_state")["processor_observation"]
            expected = START + 2 + int.from_bytes(actual[1:2], "little", signed=True)
            assert (
                after["pc"] == expected
                and before["clock_epoch"] == after["clock_epoch"]
            )
            retail_boot = dict(
                before=before,
                after=after,
                entry_bytes=actual[:2].hex(),
                original_1k_sha256=hashlib.sha256(original).hexdigest(),
                guest_1k_sha256=hashlib.sha256(actual).hexdigest(),
            )
            advanced = w.call("step", dict(unit="frames", count=1))
            assert advanced["frame"] == args.frame, advanced
        else:
            warmup(w, w.call("status"), args.frame)
        status = w.call("status")
        result = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    frames=1,
                    origin="next_frame_boundary",
                    output_root=str(out),
                    event_classes=[
                        "frame_boundary",
                        "pc98_np2kai_ia32_instruction",
                        "pc98_np2kai_ia32_instruction_fence",
                        "frame_completed",
                    ],
                ),
            ),
        )
        bundle = Path(result["bundle_path"])
        digest = result["manifest_sha256"]

        def lookup(offset):
            return json.loads(
                subprocess.check_output(
                    [
                        args.cli,
                        "lookup-np2kai-hdi-fetch",
                        bundle,
                        "--manifest-sha256",
                        digest,
                        "--hdi",
                        disk,
                        "--address",
                        hex(START + offset),
                    ]
                )
            )

        results = {
            hex(START + i): lookup(i) for i in ([0] if stock else [0, 8, 16, 0x300])
        }
        guest_edits = {}
        if stock:
            assert not results[hex(START)]["locations"]
        else:
            first = results[hex(START)]["locations"]["matching_all_bytes"]["first"]
            assert first["file_offset"] == 4096
            for offset, expected in [(9, "7f"), (16, "f8")]:
                ram = w.call(
                    "read_memory",
                    dict(memory_type="ram", address=START + offset, length=1),
                )["hex"].lower()
                assert ram == expected, ram
                guest_edits[hex(START + offset)] = ram
            skipped = results[hex(START + 8)]["locations"]["matching_observed_bytes"][
                "first"
            ]
            assert (
                skipped["fetched_mask"] == 1 and skipped["instruction_bytes"] == "7500"
            ), skipped
            changed = results[hex(START + 16)]["locations"]["differing_observed_bytes"][
                "first"
            ]
            assert [changed["original_bytes"], changed["instruction_bytes"]] == [
                "f9",
                "f8",
            ], changed
            far = results[hex(START + 0x300)]["locations"]["matching_all_bytes"][
                "first"
            ]
            assert (
                far["file_offset"],
                far["instruction_bytes"],
                far["fetched_mask"],
            ) == (4096 + 0x300, "66b878563412", 63), far
        (path / "summary.json").write_text(
            json.dumps(
                dict(
                    launch_id=launch["launch_id"],
                    host=status["emulator_identity"]["host_build"],
                    frame=args.frame,
                    retail_boot=retail_boot,
                    guest_edits=guest_edits,
                    lookups=results,
                ),
                indent=2,
            )
            + "\n"
        )
    finally:
        try:
            if launch is not None:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("output", "cli", "server"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--retail", type=Path)
    p.add_argument("--firmware", type=Path)
    p.add_argument("--frame", type=int, default=494)
    a = p.parse_args()
    if bool(a.retail) != bool(a.firmware):
        p.error("supply both --retail and --firmware")
    a.output.mkdir(parents=True, exist_ok=False)
    d, fw = generated(a.output)
    run(a, a.output / "generated", d, fw, False)
    if a.retail:
        run(a, a.output / "retail", a.retail, a.firmware, True)
