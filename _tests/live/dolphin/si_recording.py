#!/usr/bin/env python3
"""Verify GameCube SI publications, saved VI replay and actual direct/periodic reply bytes."""

import argparse
from contextlib import nullcontext
import json
from pathlib import Path
import shutil
import struct
import tempfile

from saved_dispatch import (
    BLOCK,
    FENCE,
    ROOT,
    SAVED_FENCE,
    calibrate,
    capture,
    cli_json,
    debug,
    index,
    launch,
)
from si_guest import RING, SLOTS, build

EVENT = "dolphin_gc_si_publication"
SI_FENCE = "dolphin_gc_si_fence"
FORMAT = "gc_si_pad0_replay_v1"


def ram(w):
    response = w.call(
        "read_memory", dict(memory_type="main", address=RING, length=16 + 16 * SLOTS)
    )
    data = bytes.fromhex(response["hex"])
    (count,) = struct.unpack_from(">I", data)
    return count, [struct.unpack_from(">4I", data, 16 + i * 16) for i in range(SLOTS)]


def record(w, folder, frames, save, plan=None):
    opts = dict(
        origin="external_save_alignment" if save else "next_frame_boundary",
        frames=frames,
        output_root=str(folder),
        limits={"max_host_ms": 120000},
        event_classes=[
            "frame_boundary",
            BLOCK,
            SAVED_FENCE if save else FENCE,
            EVENT,
            SI_FENCE,
            "frame_completed",
        ],
    )
    if save:
        opts["save_start"] = save
    if plan is not None:
        opts["poll_replay"] = dict(format=FORMAT, entries=plan)
    return debug(w, "record_window", opts)


def read_archive(cli, ref):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    bundle = Path(ref["bundle_path"])
    proof = cli_json(
        cli,
        "verify-controller-polls",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    )
    man = json.loads((bundle / "manifest.json").read_text())
    rows = []
    for chunk in sorted((bundle / "events").glob("*.ndjson")):
        for line in chunk.open():
            if EVENT not in line:
                continue
            event = json.loads(line)
            if event["class"] == EVENT:
                rows.append((event["frame"], event["payload"]))
    assert proof["polls"] == len(rows), proof
    return rows, proof, man


def check_ram(snapshot, start, rows, replay):
    end, ring = snapshot
    assert 1 <= end - start <= SLOTS, (start, end)
    paired = []
    for (_, p), (_, d) in zip(rows, rows[1:]):
        if p["selector"] == 0 and d["selector"] == 1:
            paired.append(
                (p["applied_hi"], p["applied_lo"], d["applied_hi"], d["applied_lo"])
            )
    assert paired
    actual = [ring[i % SLOTS] for i in range(start, end)]
    # A previously outstanding periodic latch or partially executed RAM store may cross either VI.
    assert any(
        actual[i : i + len(paired)] == paired
        for i in range(len(actual) - len(paired) + 1)
    ), (actual, paired)
    assert len(actual) - len(paired) <= 1, (actual, paired)
    if replay:
        assert {p[0] >> 16 & 0x1F7F for p in paired} == {0x100, 0x200}
        assert {p[2] >> 16 & 0x1F7F for p in paired} == {0x400, 0x800}
    return {
        "start": start,
        "end": end,
        "matched_pairs": len(paired),
        "first": paired[0],
        "last": paired[-1],
    }


def run(a, tmp):
    a.system = "gamecube"
    guest = a.content is None
    if guest:
        a.content = tmp / "si.dol"
        build(a.content)
    cli = a.bin / "emucap"
    pending = tmp / "pending"
    final = tmp / "save"
    with launch(a, tmp / "source", controlled=guest) as (w, _):
        cap = w.call("status")["recording_capability"]
        assert cap["poll_replay"] == FORMAT
        assert {EVENT, SI_FENCE} <= {e["id"] for e in cap["event_classes"]}
        w.speed({"mode": "unlimited"})
        # Stock games publish changing pictures. The synthetic guest only drives SI and VI,
        # so it must advance on native VI boundaries even while the XFB stays unchanged.
        if not guest:
            step = w.call("step", dict(unit="frames", count=a.warmup))
            assert step["status"] == "completed", step
        aligned = capture(w, tmp / "source", 2 if guest else 1)
        assert aligned["integrity"] == "complete", aligned
        shutil.rmtree(aligned["bundle_path"])
        if guest:
            initial = ram(w)[0]
            assert initial > 0, initial
        w.call("save_state", dict(path=str(pending), mark_external_origin=True))
    shutil.rmtree(tmp / "source")
    with launch(a, tmp / "calibrator") as (w, _):
        calibrate(w, pending, final)
    shutil.rmtree(tmp / "calibrator")
    save = cli_json(cli, "inspect-dolphin-save", final)
    observed = []
    plan_by_frame = {}
    roots = []
    summaries = {}
    for name, parts in [("baseline", [2]), ("split", [1, 1]), ("whole", [2])]:
        root = tmp / name
        # A sealed save can leave initial.state read-only on Windows. Let a
        # dedicated TemporaryDirectory release the baseline after stop. The
        # other two archives must stay available for the campaign comparison.
        output = (
            tempfile.TemporaryDirectory(prefix="baseline-", dir=tmp)
            if name == "baseline"
            else nullcontext(root)
        )
        with output as folder, launch(a, root) as (w, _):
            refs = []
            windows = []
            stream = []
            receipts = []
            if name == "baseline":
                parts_plan = [None]
            else:
                flat = [e for es in plan_by_frame.values() for e in es]
                parts_plan = list(plan_by_frame.values()) if len(parts) == 2 else [flat]
            assert len(parts_plan) == len(parts)
            for i, (fields, plan) in enumerate(zip(parts, parts_plan)):
                ref = record(w, Path(folder), fields, save if i == 0 else None, plan)
                rows, proof, man = read_archive(cli, ref)
                assert proof["replayed"] == (len(rows) if plan is not None else 0)
                if plan is not None:
                    assert [
                        dict(selector=p["selector"], controller_word=p["supplied_word"])
                        for _, p in rows
                    ] == plan
                receipts.append(
                    {
                        "f_start": proof["f_start"],
                        "f_end": proof["f_end"],
                        "cpu_records": proof["end_cpu_ordinal_exclusive"]
                        - proof["first_cpu_ordinal"],
                        "input_sha256": proof["input_stream_sha256"],
                        "si_counts": proof["gc_si"],
                    }
                )
                refs.append(ref)
                windows.append(man)
                stream.extend(rows)
            if name == "baseline":
                observed = stream
                for frame in range(
                    windows[0]["scope"]["f_start"], windows[0]["scope"]["f_end"]
                ):
                    plan_by_frame[frame] = []
                for i, (frame, p) in enumerate(stream):
                    # Separate periodic/direct patterns; changing individual publications exercises repeated reads.
                    word = ((0x100, 0x200) if p["selector"] == 0 else (0x400, 0x800))[
                        (i // 2) % 2
                    ]
                    plan_by_frame[frame].append(
                        dict(selector=p["selector"], controller_word=word)
                    )
                assert observed, (
                    "no standard pad0 publication in selected optical or generated interval"
                )
            else:
                assert len(observed) == len(stream)
                for (_, o), (_, p) in zip(observed, stream):
                    assert o["selector"] == p["selector"]
                    assert p["applied_lo"] == p["native_lo"]
                    assert p["applied_hi"] == (
                        (p["native_hi"] & ~0x1F7F0000) | (p["supplied_word"] << 16)
                    )
                roots.append(index(root, refs, windows))
            summary = {
                "periodic": sum(p["selector"] == 0 for _, p in stream),
                "direct": sum(p["selector"] == 1 for _, p in stream),
                "manifests": [r["manifest_sha256"] for r in refs],
                "windows": receipts,
            }
            if guest:
                summary["ram"] = check_ram(ram(w), initial, stream, name != "baseline")
            summaries[name] = summary
            if name == "baseline":
                runtime = windows[0]["runtime"]
    comparison = cli_json(cli, "compare-instruction-campaigns", *roots)
    assert (
        comparison["first"]["runtime"]["launch_id"]
        != comparison["second"]["runtime"]["launch_id"]
    )
    return dict(
        runtime=runtime,
        media=a.content.name,
        save_sha256=save["sha256"],
        saved_frame=save["alignment"]["saved_frame"],
        runs=summaries,
        instruction_records=comparison["first"]["instruction_records"],
        controller_polls=comparison["first"]["controller_polls"],
        dispatch_sha256=comparison["dispatch_sha256"],
    )


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    for arg in ("content", "native", "scratch"):
        ap.add_argument("--" + arg, type=Path)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    ap.add_argument("--repo", type=Path, default=ROOT)
    ap.add_argument("--warmup", type=int, default=8)
    a = ap.parse_args()
    for k, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, k, v.resolve())
    a.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="gc-si-", dir=a.scratch) as work:
        result = run(a, Path(work))
        (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
