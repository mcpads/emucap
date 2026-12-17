#!/usr/bin/env python3
"""Verify R4300 compact blocks from cold PIF HLE through the first rendered graphics task."""

import argparse
import hashlib
import json
import os
import runpy
import subprocess
from pathlib import Path

from compact_rows import decoded, reject_modified_first_block, RAW
from dispatch_recording import ROOT, Witness, free_port, FENCE

BLOCK = "n64_r4300_instruction_block"
ENTRY = "n64_r4300_launch_fence"


def record(
    args,
    label,
    rom,
    partition,
    expected,
    physical_limit=None,
    opcode=BLOCK,
    observe=None,
):
    out = args.output / label
    out.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_M64P_BIN=str(args.bin / "emucap-mupen64plus"),
        EMUCAP_PORT=str(free_port()),
    )
    if args.native:
        env["EMUCAP_M64P_ROOT"] = str(args.native)
    else:
        env.pop("EMUCAP_M64P_ROOT", None)
        env.pop("EMUCAP_M64P_BIN", None)
    package = (
        args.native
        or args.repo / "adapters/mupen64plus/work/mupen64plus-bundle-src-2.6.0/test"
    )
    host = json.loads((package / "emucap-mupen64plus-build.json").read_bytes())
    w = Witness(out, env, args.bin / "emucap-mcp")
    windows = []
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="n64",
                content_path=str(rom),
                sound=False,
                display=False,
                start_frozen=True,
            ),
        )
        status = w.call("status")
        assert any(
            c["id"] == BLOCK for c in status["recording_capability"]["event_classes"]
        )
        assert status["launch_start"]["ordinal"] == status["launch_start"]["tick"] == 0
        for index, frames in enumerate(partition):
            limits = {"max_host_ms": 120000}
            if physical_limit:
                limits["max_events"] = physical_limit
            window = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=(
                            "next_frame_boundary"
                            if index
                            else "launch_first_instruction"
                        ),
                        frames=frames,
                        event_classes=[
                            "frame_boundary",
                            opcode,
                            FENCE if index else ENTRY,
                            "frame_completed",
                        ],
                        output_root=str(out),
                        limits=limits,
                    ),
                ),
            )
            manifest = json.loads(
                (Path(window["bundle_path"]) / "manifest.json").read_bytes()
            )
            assert manifest["runtime"]["emulator_build"] == host["core_sha256"]
            assert (
                manifest["runtime"]["emulator_patchset_sha256"]
                == host["patchset_sha256"]
            )
            cmd = [
                args.bin / "emucap",
                "verify-instruction-trace",
                window["bundle_path"],
                "--manifest-sha256",
                window["manifest_sha256"],
            ]
            if not index:
                cmd.extend(["--n64-launch-rom", rom])
            checked = subprocess.run(cmd, capture_output=True, text=True)
            if physical_limit:
                assert window["integrity"] != "complete" and checked.returncode, window
                return window
            assert (
                window["integrity"] == "complete"
                and window["dropped"] == 0
                and checked.returncode == 0
            ), (window, checked.stderr)
            result = json.loads(checked.stdout)
            observation = observe(w, window, result) if observe else {}
            windows.append(
                {
                    **window,
                    **observation,
                    "logical_rows": result["instruction_records"],
                    "runtime": manifest["runtime"]["emulator_build"],
                }
            )
        if expected is not None:
            assert sum(r["logical_rows"] for r in windows) == expected, windows
        campaign = out / "campaign.jsonl"
        campaign.write_text(
            "".join(
                json.dumps(v) + "\n"
                for v in [
                    dict(
                        origin="launch_first_instruction",
                        f_start=0,
                        f_end=sum(partition),
                    ),
                    *[
                        {k: w[k] for k in ("bundle_path", "manifest_sha256")}
                        for w in windows
                    ],
                ]
            )
        )
        return {"campaign": str(campaign), "windows": windows}
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("output", "bin"):
        ap.add_argument("--" + k, type=Path, required=True)
    ap.add_argument("--native", type=Path)
    ap.add_argument("--repo", type=Path, default=ROOT)
    ap.add_argument("--stock-only", action="store_true")
    a = ap.parse_args()
    a.output = a.output.resolve()
    a.output.mkdir(parents=True, exist_ok=False)
    if a.stock_only:
        native = (
            a.native
            or a.repo / "adapters/mupen64plus/work/mupen64plus-bundle-src-2.6.0/test"
        )
        evidence = record(a, "stock", native / "m64p_test_rom.v64", [1], 6875042)
    else:
        early = runpy.run_path(
            str(ROOT / "_tests/live/n64/rendered-dispatch.py")
        )["early_task_rom"]()
        media = a.output / "early-task.z64"
        media.write_bytes(early)
        first = record(a, "split", media, [1, 1], 9)
        second = record(a, "whole", media, [2], 9)
        compared = json.loads(
            subprocess.check_output(
                [
                    a.bin / "emucap",
                    "compare-instruction-campaigns",
                    first["campaign"],
                    second["campaign"],
                ]
            )
        )
        raw = record(a, "raw", media, [2], 9, opcode=RAW)
        assert decoded(first) == decoded(second) == decoded(raw)
        reject_modified_first_block(a.bin / "emucap", a.output, first["windows"][0])
        evidence = dict(
            raw=raw,
            split=first,
            whole=second,
            compared=compared,
            rom_sha256=hashlib.sha256(early).hexdigest(),
            truncation=record(a, "low-limit", media, [1], 5, 3),
        )
    (a.output / "summary.json").write_text(json.dumps(evidence, indent=2) + "\n")


if __name__ == "__main__":
    main()
