#!/usr/bin/env python3
"""Qualify cold firmware, reject an ITF clock reset, compare the post-boot PIT guest separately."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from processor_clock import ROOT, fixture
from marked_dispatch import launch
import campaign_stream

CPU = "pc98_np2kai_ia32_instruction"
COLD = "pc98_np2kai_ia32_launch_fence"
FRAME = "pc98_np2kai_ia32_instruction_fence"


def request(w, rev, out, n, origin, expect_error=False):
    return w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=rev,
            arguments=dict(
                origin=origin,
                frames=n,
                output_root=str(out),
                limits=dict(max_host_ms=120000),
                event_classes=[
                    "frame_boundary",
                    CPU,
                    COLD if origin == "launch_first_instruction" else FRAME,
                    "frame_completed",
                ],
            ),
        ),
        error=expect_error,
    )


def image(out, repo):
    disk, fw = fixture(out)
    binary = out / "timer.bin"
    subprocess.run(
        [
            "nasm",
            "-f",
            "bin",
            repo / "adapters/np2kai/tests/timer-boot.asm",
            "-o",
            binary,
        ],
        check=True,
    )
    code = binary.read_bytes()
    with disk.open("r+b") as f:
        f.seek(4096)
        f.write(code)
    return disk, fw, code


def read_rows(path):
    for f in sorted((path / "events").glob("*.ndjson")):
        with f.open("rb") as stream:
            for line in stream:
                yield json.loads(line)


def run(args, top, mode):
    disk, fw, code = image(top, args.repo)
    cli = args.bin / "emucap"
    if mode == "cold":
        reports = []
        indices = []
        for i in (1, 2):
            folder = top / str(i)
            with launch(args, folder, disk, fw) as w:
                rev = w.call("status")["capability_revision"]
                ref = request(w, rev, folder, 1, "launch_first_instruction")
                assert ref["integrity"] == "complete" and not ref["dropped"], ref
                out = Path(ref["bundle_path"])
                report = json.loads(
                    subprocess.check_output(
                        [
                            cli,
                            "verify-instruction-trace",
                            out,
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                row = next(e for e in read_rows(out) if e["class"] == CPU)
                p = row["payload"]
                assert (
                    p["cs"],
                    p["cs_base"],
                    p["eip"],
                    p["pc"],
                    p["instruction_bytes"],
                    p["fetched_mask"],
                ) == (0xF000, 0xF0000, 0xFFF0, 0xFFFF0, "ea000080fd", 31), p
                denied = request(w, rev, folder, 1, "launch_first_instruction", True)
                assert "pristine" in str(denied), denied
                manifest = json.loads((out / "manifest.json").read_bytes())
                runtime = manifest["runtime"]
                assert (
                    runtime["emulator_build"] and len(runtime["emulator_build"]) == 64
                )
                assert (
                    runtime["emulator_build"]
                    == bytes.fromhex(runtime["emulator_build"]).hex()
                )
                index = folder / "cold.jsonl"
                index.write_text(
                    json.dumps(
                        dict(origin="launch_first_instruction", f_start=0, f_end=1)
                    )
                    + "\n"
                    + json.dumps(
                        {k: ref[k] for k in ("bundle_path", "manifest_sha256")}
                    )
                    + "\n"
                )
                indices.append(index)
                reports.append(
                    dict(
                        receipt=report,
                        first={
                            k: p[k]
                            for k in (
                                "ordinal",
                                "eip",
                                "pc",
                                "cs",
                                "cs_base",
                                "instruction_bytes",
                                "fetched_mask",
                            )
                        },
                        manifest=ref["manifest_sha256"],
                        wrong_late=denied,
                    )
                )
        assert (
            reports[0]["receipt"]["instruction_records"]
            == reports[1]["receipt"]["instruction_records"]
        )
        cmp = json.loads(
            subprocess.check_output([cli, "compare-instruction-campaigns", *indices])
        )
        return dict(runs=reports, comparison=cmp)
    if mode == "reset":
        folder = top / "cross"
        with launch(args, folder, disk, fw) as w:
            rev = w.call("status")["capability_revision"]
            assert (
                w.call("step", dict(unit="frames", count=493))["status"] == "completed"
            )
            denial = request(w, rev, folder, 1, "next_frame_boundary", True)
            assert (
                "native video frame, epoch or dispatch fence moved unexpectedly"
                in str(denial)
            ), denial
            return dict(scope=[493, 494], public_error=denial)
    runs = []
    with campaign_stream.compare(cli) as verifier:
        for run, win in enumerate((12, 16), 1):
            d = top / str(run)
            with launch(args, d, disk, fw) as w:
                rev = w.call("status")["capability_revision"]
                assert (
                    w.call("step", dict(unit="frames", count=500))["status"]
                    == "completed"
                )

                def ram():
                    return bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(memory_type="cpu", address=0x5000, length=6),
                        )["hex"]
                    )

                baseline = ram()
                assert baseline[4:] == bytes.fromhex("a598")
                first = int.from_bytes(baseline[:2], "little")
                assert first == int.from_bytes(baseline[2:4], "little")
                end = 500 + args.frames
                campaign_stream.begin(verifier, "next_frame_boundary", 500, end)
                guest_base = 0x1FC00
                hlt = code.index(b"\xf4")
                handler = code.index(bytes.fromhex("ff060050"))
                iret = code.index(b"\xcf")
                count = returns = 0
                rows = empty = 0
                prior = None
                window = 0
                for frame in range(500, end, win):
                    length = min(win, end - frame)
                    ref = request(w, rev, d, length, "next_frame_boundary")
                    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
                    out = Path(ref["bundle_path"])
                    occupied = set()
                    for e in read_rows(out):
                        if e["class"] != CPU:
                            continue
                        p = e["payload"]
                        pc = p["pc"] - guest_base
                        bits = bytes.fromhex(p["instruction_bytes"])
                        assert 0 <= pc < len(code) and all(
                            bits[k] == code[pc + k]
                            for k in range(len(bits))
                            if p["fetched_mask"] & (1 << k)
                        ), p
                        if pc == handler:
                            assert (
                                prior in (None, hlt)
                                and p["esp"] & 0xFFFF == 0xFEFA
                                and p["eflags"] & 0x200 == 0
                            ), p
                            count += 1
                        if pc == hlt + 1:
                            assert (
                                prior in (None, iret)
                                and p["esp"] & 0xFFFF == 0xFF00
                                and p["eflags"] & 0x200
                            ), p
                            returns += 1
                        rows += 1
                        occupied.add(e["frame"])
                        prior = pc
                    empty += length - len(occupied)
                    window += 1
                    campaign_stream.release_window(
                        verifier, ref, d, run, window, frame + length
                    )
                final = ram()
                assert count == returns and (first + count) & 0xFFFF == int.from_bytes(
                    final[:2], "little"
                ) == int.from_bytes(final[2:4], "little"), (count, returns, final)
                runs.append(
                    dict(
                        services=count,
                        returns=returns,
                        dispatches=rows,
                        empty_frames=empty,
                        first_ram=baseline.hex(),
                        final_ram=final.hex(),
                    )
                )
        result = campaign_stream.finish(verifier)
    assert (
        runs[0] == runs[1]
        and runs[0]["dispatches"] == result["first"]["instruction_records"]
    )
    return dict(guest=runs[0], comparison=result)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--mode", choices=("cold", "reset", "postboot"), required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--core", type=Path)
    p.add_argument("--build-info", type=Path)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    if a.frames < 2 or bool(a.core) != bool(a.build_info):
        p.error("choose at least two frames and supply core overrides as a pair")
    with tempfile.TemporaryDirectory(prefix="np2-timer-") as tmp:
        result = run(a, Path(tmp), a.mode)
    a.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
