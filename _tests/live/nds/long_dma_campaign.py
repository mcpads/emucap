#!/usr/bin/env python3
"""Compare two cold direct-entry dual-CPU recordings through repeated VBlank and DMA IRQs."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import struct
import shutil
import subprocess

from dma_fixture import channels, make
from dma_irq_recording import CLASSES, CPU, EVENT
from processor_clock import ROOT, Witness, free_port

ENTRY = "nds_scheduler_launch_fence"
SCHEDULER = CPU + "_fence"
LANES = ("arm9", "arm7")


def checked(cli, *argv):
    return json.loads(subprocess.check_output([cli, *argv]))


def write_index(out, label, origin, start, end, refs):
    path = out / (label + ".jsonl")
    header = dict(origin=origin, f_start=start, f_end=end)
    path.write_text("".join(json.dumps(v) + "\n" for v in [header, *refs]))
    return path


def scan(ref):
    root = Path(ref["bundle_path"])
    frames = {}
    fences = []
    first = {}
    for f in sorted((root / "events").glob("*.ndjson")):
        with f.open() as lines:
            for e in map(json.loads, lines):
                p = e["payload"]
                counts = frames.setdefault(e["frame"], Counter())
                if e["class"] in (ENTRY, SCHEDULER):
                    fences.append(
                        tuple(
                            p[k]
                            for k in (
                                "epoch",
                                "ordinal",
                                "arm9_ordinal",
                                "arm9_tick",
                                "arm7_ordinal",
                                "arm7_tick",
                            )
                        )
                    )
                elif e["class"] == CPU:
                    c = p["cpu_id"]
                    first.setdefault(c, p)
                    counts["cpu", c] += 1
                    if (
                        p["opcode"] == (0xEE075F90, 0xE5C45000)[c]
                        and p["pc"] == (0x02000050, 0x03800058)[c]
                    ):
                        if c:
                            assert p["r4"] == 0x04000301 and p["r5"] == 0x80
                        counts["sleep", c] += 1
                    if p["pc"] == (0xFFFF0018, 0x18)[c]:
                        assert p["cpsr"] & 31 == 0x12
                        counts["vector", c] += 1
                elif e["class"] == EVENT:
                    c = p["cpu_id"]
                    if p["kind"] == 0:
                        assert p["channel"] == (0, 2)[c] and p["irq_requested"]
                        counts["dma", c] += 1
                    if p["kind"] == 2 and p["source_sequence_plus_one"]:
                        assert p["vector_pc"] == (0xFFFF0018, 0x18)[c]
                        counts["accepted", c] += 1
    assert len(fences) == 2
    return frames, fences, first


def capture(args, cart, size, out):
    out.mkdir(parents=True)
    output = out / "bundles"
    output.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    env.pop("EMUCAP_DESMUME_BIN", None)
    env.pop("EMUCAP_NDS_BRIDGE_BIN", None)
    w = Witness(out, env, args.bin / "emucap-mcp")
    handle = None
    cli = args.bin / "emucap"
    try:
        w.process.initialize()
        handle = w.launch_frozen("nds", cart)
        st = w.call("status")
        entry = st["launch_start"]
        assert entry["controlled"] and entry["global_ordinal"] == 0
        assert size <= st["recording_capability"]["limits"]["max_frames"]
        refs = []
        totals = Counter()
        previous = None
        start = 0
        while start < args.frames:
            n = 1 if start == 0 else min(size, args.frames - start)
            origin = "next_frame_boundary" if start else "launch_first_instruction"
            classes = (
                CLASSES if start else ["frame_boundary", CPU, ENTRY, "frame_completed"]
            )
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=n,
                        event_classes=classes,
                        output_root=str(output),
                        limits=dict(max_host_ms=120000),
                    ),
                ),
            )
            assert (
                ref["integrity"] == "complete"
                and ref["dropped"] == 0
                and ref["frames"] == n
            ), ref
            row = {k: ref[k] for k in ("bundle_path", "manifest_sha256")}
            frames, fences, first = scan(row)
            assert set(frames) == set(range(start, start + n)), frames.keys()
            if previous is not None:
                assert previous == fences[0], (previous, fences[0])
            else:
                assert fences[0][1:3] == (0, 0) and fences[0][4] == 0
                rom = cart.read_bytes()
                for c, name in enumerate(LANES):
                    off, pc, dest, _ = struct.unpack_from("<4I", rom, 0x20 + 16 * c)
                    r = first[c]
                    assert (
                        r["local_ordinal"] == 0
                        and r["pc"] == pc == entry[name + "_entry_pc"]
                    )
                    assert (
                        r["opcode"]
                        == int.from_bytes(
                            rom[off + pc - dest : off + pc - dest + 4], "little"
                        )
                        == entry[name + "_entry_opcode"]
                    )
            for frame, counts in frames.items():
                for c in range(2):
                    assert counts["sleep", c] == 1, (frame, counts)
                    if frame:
                        assert (
                            counts["dma", c] == counts["accepted", c] == 1
                            and counts["vector", c] == 2
                        ), (frame, counts)
                totals.update(counts)
            previous = fences[1]
            refs.append(row)
            start += n
        for c, _, width, _, dst, vals in channels():
            result = w.call(
                "read_memory",
                dict(memory_type=LANES[c], address=dst, length=width * len(vals)),
            )
            assert bytes.fromhex(result["hex"]) == b"".join(
                v.to_bytes(width, "little") for v in vals
            )
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()
    indexes = [
        write_index(out, "launch", "launch_first_instruction", 0, 1, refs[:1]),
        write_index(out, "dma", "next_frame_boundary", 1, args.frames, refs[1:]),
    ]
    reports = [checked(cli, "verify-instruction-campaign", p) for p in indexes]
    dma = reports[1]["nds_dma_irq"]
    expected = [args.frames - 1] * 2
    assert (
        dma["completions"] == dma["irq_requests"] == dma["uniquely_linked"] == expected
    )
    result = dict(
        partition=size,
        windows=len(refs),
        origin=entry,
        terminal_fence=previous,
        per_cpu={
            k: [totals[k, c] for c in range(2)]
            for k in ("cpu", "sleep", "vector", "dma", "accepted")
        },
        receipts=reports,
    )
    assert sum(result["per_cpu"]["cpu"]) == sum(
        r["instruction_records"] for r in reports
    )
    (out / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    return indexes, result


def finalize(result, output, repo, keep_archives):
    native = (
        repo
        / "adapters/desmume-nds/work/src/desmume/src/frontend/posix/build-headless/cli/desmume-cli"
    )
    metadata = json.loads(native.with_name("emucap-desmume-build.json").read_bytes())
    binary_sha = hashlib.sha256(native.read_bytes()).hexdigest()
    assert binary_sha == metadata["binary_sha256"]
    for run in result["runs"]:
        for receipt in run["receipts"]:
            runtime = receipt["runtime"]
            assert runtime["emulator_build"] == binary_sha
            assert runtime["emulator_patchset_sha256"] == metadata["patchset_sha256"]
            assert runtime["content"]["sha256"] == result["media_sha256"]
        counts = run["per_cpu"]
        assert counts["sleep"] == [result["frames"]] * 2
        assert counts["dma"] == counts["accepted"] == [result["frames"] - 1] * 2
    (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    if not keep_archives:
        for run in result["runs"]:
            directory = output / str(run["partition"])
            for name in ("bundles", "home"):
                shutil.rmtree(directory / name)
            for name in (
                "requests.jsonl",
                "mcp-stderr.log",
                "launch.jsonl",
                "dma.jsonl",
            ):
                (directory / name).unlink(missing_ok=True)
        (output / "dual.nds").unlink()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=[15, 16])
    p.add_argument(
        "--keep-archives",
        action="store_true",
        help="keep verified raw bundles and session homes",
    )
    a = p.parse_args()
    if a.frames < 3 or not 1 <= min(a.windows) < max(a.windows) <= 16:
        p.error("need two different window sizes in 1..16 and at least 3 frames")
    a.repo = a.repo.resolve()
    a.bin = (a.bin or a.repo / "target/release").resolve()
    a.output = a.output.resolve()
    a.output.mkdir(exist_ok=False, parents=True)
    cart = a.output / "dual.nds"
    make(cart, True, "enabled")
    with ThreadPoolExecutor(2) as pool:
        jobs = [
            pool.submit(capture, a, cart, size, a.output / str(size))
            for size in a.windows
        ]
        runs = [j.result() for j in jobs]
    comparisons = [
        checked(
            a.bin / "emucap",
            "compare-instruction-campaigns",
            runs[0][0][i],
            runs[1][0][i],
        )
        for i in range(2)
    ]
    assert runs[0][1]["per_cpu"] == runs[1][1]["per_cpu"]
    result = dict(
        frames=a.frames,
        media_sha256=hashlib.sha256(cart.read_bytes()).hexdigest(),
        runs=[r[1] for r in runs],
        comparisons=comparisons,
    )
    finalize(result, a.output, a.repo, a.keep_archives)


if __name__ == "__main__":
    main()
