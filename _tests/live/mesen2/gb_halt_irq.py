"""Verify the independent SM83 device/service observer for the HALT campaign guest."""

from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

ROW = struct.Struct("<QQQHHHHBBBBBB")
BLOCK = "gb_sm83_irq_source_block"
FENCE = "gb_sm83_irq_source_fence"


def observe(args, d, model, rom, exe, window, witness, free_port):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(d / "home"),
        MESEN_BIN=str(exe),
    )
    w = witness(d, env, args.bin / "emucap-mcp")
    total = Counter()
    vectors = Counter()
    hist = Counter()
    counts = hashlib.sha256()
    previous = None
    first = None
    timer_requests = 0
    bytes_digest = hashlib.sha256()
    count = 0
    timing = {}
    try:
        w.process.initialize()
        handle = w.launch_frozen(model, rom)
        try:
            revision = w.call("status")["capability_revision"]
            for start in range(0, args.frames, window):
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=revision,
                        arguments=dict(
                            origin=(
                                "launch_first_instruction"
                                if not start
                                else "next_frame_boundary"
                            ),
                            frames=window,
                            event_classes=[
                                "frame_boundary",
                                BLOCK,
                                FENCE,
                                "frame_completed",
                            ],
                            output_root=str(d),
                        ),
                    ),
                )
                assert ref["integrity"] == "complete" and not ref["dropped"], ref
                out = Path(ref["bundle_path"])
                receipt = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-gb-irq",
                            out,
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                runtime = json.loads((out / "manifest.json").read_bytes())["runtime"]
                for k, v in receipt.items():
                    if not isinstance(v, dict) or "pairs" not in v:
                        continue
                    old = timing.setdefault(
                        k, dict(min=v["min"], max=v["max"], pairs=0)
                    )
                    old.update(
                        min=min(old["min"], v["min"]),
                        max=max(old["max"], v["max"]),
                        pairs=old["pairs"] + v["pairs"],
                    )
                assert len(receipt["frames"]) == window
                for i, f in enumerate(receipt["frames"]):
                    assert f["frame"] == start + i
                    lo, hi = f["opening"], f["closing"]
                    if first is None:
                        first = lo
                    if previous is not None:
                        assert previous == lo, (previous, lo)
                    previous = hi
                    n = hi["fetches"] - lo["fetches"]
                    hist[n] += 1
                    counts.update(n.to_bytes(8, "little"))
                    timer_requests += f["device_requests"]["by_source"][2]
                for member in sorted((out / "events").glob("*.ndjson")):
                    for line in member.read_bytes().splitlines():
                        e = json.loads(line)
                        if e["class"] != BLOCK:
                            continue
                        raw = bytes.fromhex(e["payload"]["data"])
                        bytes_digest.update(raw)
                        for row in ROW.iter_unpack(raw):
                            phase = row[7]
                            total[phase] += 1
                            count += 1
                            if phase == 6:
                                vectors[row[4]] += 1
            assert (
                list(vectors) == [0x50]
                and timer_requests == total[2] == total[6] == total[9] == total[12]
            ), (total, vectors, timer_requests)
        finally:
            w.call("stop", dict(launch_id=handle["launch_id"]))
    finally:
        w.process.close()
    return dict(
        first=first,
        last=previous,
        frames=args.frames,
        phase_counts=total,
        vectors=vectors,
        timer_requests=timer_requests,
        frame_instruction_histogram=hist,
        per_frame_fetch_count_sha256=counts.hexdigest(),
        native_rows=count,
        native_rows_sha256=bytes_digest.hexdigest(),
        timing=timing,
        runtime=runtime,
    )
