#!/usr/bin/env python3
"""Compare independently partitioned GBA VBlank IRQ recordings from the BIOS reset entry."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import importlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

archive = importlib.import_module("gba-irq-archive")
ROOT = archive.ROOT


def campaign(top, window, total, bins):
    directory = top / str(window)
    directory.mkdir()
    bios, rom, ret = archive.fixture(directory, "subs")
    env = dict(
        os.environ,
        EMUCAP_PORT=str(archive.free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(directory / "home"),
        EMUCAP_GBA_BIOS=str(bios),
    )
    w = archive.Witness(directory, env, bins / "emucap-mcp")
    handle = None
    refs = []
    transitions = 0
    cpu = 0
    try:
        w.process.initialize()
        handle = w.launch_frozen("gba", rom)
        status = w.call("status")
        for start in range(0, total, window):
            origin = "launch_first_instruction" if start == 0 else "next_frame_boundary"
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=window,
                        event_classes=archive.CLASSES,
                        output_root=str(directory),
                    ),
                ),
            )
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            count, edges = archive.decode(ref, ret, True)
            assert [edge[-1] for edge in edges] == [0, 1] * (
                window - int(start == 0)
            ), (start, len(edges))
            if not start:
                dispatch = next(
                    e for e in archive.events(ref) if e["class"] == archive.guest.CPU
                )
                assert (
                    dispatch["payload"]["pc"] == 0
                    and dispatch["payload"]["ordinal"] == 0
                )
            refs.append(dict(ref, origin=origin, f_start=start, f_end=start + window))
            transitions += len(edges)
            cpu += count
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()
    index = archive.write_index(directory / "campaign.jsonl", refs)
    result = json.loads(
        subprocess.check_output([bins / "emucap", "verify-instruction-campaign", index])
    )
    assert (
        result["instruction_records"] == cpu
        and result["windows"] == len(refs)
        and transitions == 2 * (total - 1)
    )
    return index, result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=(120, 240))
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    a = p.parse_args()
    if (
        a.frames <= 0
        or min(a.windows) <= 0
        or a.windows[0] == a.windows[1]
        or any(a.frames % n for n in a.windows)
    ):
        p.error("choose two different window sizes dividing the frame count")
    with tempfile.TemporaryDirectory(prefix="emucap-gba-irq-campaign-") as scratch:
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = [
                pool.submit(campaign, Path(scratch), n, a.frames, a.bin.resolve())
                for n in a.windows
            ]
            runs = [job.result() for job in jobs]
        result = json.loads(
            subprocess.check_output(
                [
                    a.bin / "emucap",
                    "compare-instruction-campaigns",
                    runs[0][0],
                    runs[1][0],
                ]
            )
        )
        print(
            json.dumps(
                dict(
                    frames=a.frames,
                    windows=a.windows,
                    receipts=[r[1] for r in runs],
                    comparison=result,
                ),
                indent=2,
            )
        )
