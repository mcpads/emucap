#!/usr/bin/env python3
"""Compare Remote1 IOS deliveries and guest-consumed bytes across calibrated Wii VI partitions."""

import argparse
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from saved_dispatch import (
    BLOCK,
    FENCE as CPU_FENCE,
    ROOT,
    SAVED_FENCE,
    calibrate,
    cli_json,
    debug,
    index,
    launch,
)
from wii_acl_guest import EVENT, FENCE, FORMAT, sample, source, symbols

MASK = 0x9F1F


def capture_acl(w, folder, frames, save, plan, *, incomplete=False):
    opts = dict(
        frames=frames,
        origin="external_save_alignment" if save else "next_frame_boundary",
        output_root=str(folder),
        event_classes=[
            "frame_boundary",
            BLOCK,
            SAVED_FENCE if save else CPU_FENCE,
            EVENT,
            FENCE,
            "frame_completed",
        ],
        limits={"max_host_ms": 120000},
    )
    if save:
        opts["save_start"] = save
    if plan is not None:
        opts["poll_replay"] = dict(format=FORMAT, entries=plan)
    ref = debug(w, "record_window", opts)
    if incomplete:
        assert ref["integrity"] != "complete", ref
        return ref
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    return ref


def reject_short_plan(a, work, save, entries):
    assert len(entries) > 1
    folder = work / "short-plan"
    with launch(a, folder) as (w, _):
        ref = capture_acl(w, folder, 2, save, entries[:-1], incomplete=True)
        bundle = Path(ref["bundle_path"])
        manifest = json.loads((bundle / "manifest.json").read_text())
        rejected = subprocess.run(
            [
                a.bin / "emucap",
                "verify-controller-polls",
                bundle,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            capture_output=True,
            text=True,
        )
        assert rejected.returncode != 0 and "complete" in rejected.stderr
        terminal = manifest["terminal"]
        assert terminal["execution_outcome"] == "loss_detected"
        assert "replay selector or plan length" in terminal["reason"]
        assert manifest["loss"]["truncated"] and manifest["loss"]["dropped"] > 0
        assert manifest["cleanup"]["hooks"] == manifest["cleanup"]["sink"] == "released"
        assert w.call("status")["state"] == "frozen"
        return {
            k: manifest[k] for k in ("loss", "cleanup", "terminal") if k in manifest
        } | {
            "integrity": ref["integrity"],
            "offline_rejection": rejected.stderr.strip(),
        }


def rows(ref):
    folder = Path(ref["bundle_path"])
    data = []
    fences = []
    for ck in sorted((folder / "events").glob("*.ndjson")):
        with ck.open() as fp:
            for line in fp:
                if EVENT not in line and FENCE not in line:
                    continue
                event = json.loads(line)
                cls = event["class"]
                p = event["payload"]
                assert event["clock"]["domain"] == "dolphin.wii_ios_acl_delivery"
                if cls == FENCE:
                    fences.append(p)
                elif cls == EVENT:
                    src = bytes.fromhex(p["native_report_hex"])
                    actual = bytes.fromhex(p["applied_report_hex"])
                    assert p["endpoint"] == 0x82 and p["handle"] == 0x100
                    assert p["source_tick"] <= event["clock"]["tick"]
                    assert (
                        src[:2] == actual[:2] == bytes([0xA1, p["report_id"]])
                        and src[4:] == actual[4:]
                    )
                    native = int.from_bytes(src[2:4], "little")
                    expected = (
                        ((native & ~MASK) | p["supplied_word"])
                        if p["replayed"]
                        else native
                    )
                    assert actual[2:4] == expected.to_bytes(2, "little")
                    data.append((event["frame"], p))
    assert fences and len(fences) % 2 == 0
    for a, b in zip(fences[::2], fences[1::2]):
        assert not a["closing"] and b["closing"] and b["dropped"] == a["dropped"]
        assert (
            a["pending"] + b["next_source_ordinal"] - a["next_source_ordinal"]
            == b["pending"] + b["ordinal"] - a["ordinal"]
        )
    assert fences[-1]["ordinal"] - fences[0]["ordinal"] == len(data)
    return data, fences, json.loads((folder / "manifest.json").read_text())


def ram_oracle(start, end, deliveries):
    before = start["count"]
    after = end["count"]
    assert 0 < after - before <= 64, (before, after)
    guest = end["records"]
    consumed = [guest[i % 64] for i in range(before, after)]
    expected = []
    for _, p in deliveries:
        report = bytes.fromhex(p["applied_report_hex"])
        expected.append((p["guest_address"], p["handle"], p["cid"], report.hex()))
    actual = []
    for addr, raw in consumed:
        data = bytes.fromhex(raw)
        handle, acl_size, l2cap_size, cid = struct.unpack_from("<4H", data)
        assert acl_size == len(data) - 4 and l2cap_size == len(data) - 8
        actual.append((addr, handle & 0xFFF, cid, data[8:].hex()))
    # A posted IOS transfer can await its PPC completion callback at either VI.
    candidates = [
        (a, b)
        for a in range(2)
        for b in range(2)
        if len(expected) - b > 0 and actual[a:] == expected[: len(expected) - b]
    ]
    assert candidates, (actual, expected)
    a, b = min(candidates, key=sum)
    return dict(
        consumed=after - before,
        verified=len(actual) - a,
        prior_callbacks=a,
        pending_callbacks=b,
        first=actual[a],
        last=actual[-1],
        digital_words=sorted(
            {
                int.from_bytes(bytes.fromhex(p[3])[2:4], "little") & MASK
                for p in actual[a:]
            }
        ),
        wpad=list(end["wpad"][2:9]),
    )


def complete(a, work, src, save):
    sym = symbols(a.symbols) if a.symbols else None
    cli = a.bin / "emucap"
    plans = {}
    refs_for_compare = []
    results = {}
    for name, partition in [("observe", (2,)), ("split", (1, 1)), ("whole", (2,))]:
        folder = work / name
        with launch(a, folder) as (w, _):
            stream = []
            refs = []
            manifests = []
            windows = []
            entries = [x for v in plans.values() for x in v]
            for n, frames in enumerate(partition):
                plan = (
                    None
                    if name == "observe"
                    else (list(plans.values())[n] if name == "split" else entries)
                )
                r = capture_acl(w, folder, frames, save if n == 0 else None, plan)
                data, fences, man = rows(r)
                if a.queue_seam and name == "split" and n == 1:
                    assert fences[0]["pending"] > 0
                    assert any(p["inherited"] for _, p in data)
                if plan is not None:
                    assert [
                        dict(
                            selector=p["report_id"], controller_word=p["supplied_word"]
                        )
                        for _, p in data
                    ] == plan
                assert all(p["replayed"] == (plan is not None) for _, p in data)
                stream.extend(data)
                refs.append(r)
                manifests.append(man)
                windows.append(
                    dict(
                        manifest=r["manifest_sha256"],
                        opening=fences[0],
                        closing=fences[-1],
                    )
                )
            if name == "observe":
                plans = {
                    f: [] for f in range(man["scope"]["f_start"], man["scope"]["f_end"])
                }
                for frame, p in stream:
                    # A held on both fields is visible to WPAD's once-per-retrace sample.
                    plans[frame].append(
                        dict(selector=p["report_id"], controller_word=0x0800)
                    )
                if sym:
                    # Keep the final poll at A for WPAD while the DMA ring also observes
                    # B on a different report within the same rendered field.
                    for entries in plans.values():
                        if len(entries) >= 3:
                            entries[1]["controller_word"] = 0x0400
                    assert any(
                        e["controller_word"] == 0x0400
                        for es in plans.values()
                        for e in es
                    )
                assert stream
            inherited = [p for _, p in stream if p["inherited"]]
            assert src["queue"]["version"] == 2
            assert (
                "".join(p["native_report_hex"] for p in inherited)
                == src["queue"]["reports_le"]
            )
            if a.queued:
                tags = bytes.fromhex(src["queue"]["tags_le"])
                expected_sources = [
                    (epoch, ordinal, tick, cid, report)
                    for role, report, cid, ordinal, tick, epoch in struct.iter_unpack(
                        "<BBHQQQ", tags
                    )
                    if role == 1
                ]
                assert expected_sources and len(inherited) == len(expected_sources)
                assert [
                    (
                        p["source_epoch"],
                        p["source_ordinal"],
                        p["source_tick"],
                        p["cid"],
                        p["report_id"],
                    )
                    for p in inherited
                ] == expected_sources
                assert all(p["queued"] for p in inherited), stream
            else:
                assert not inherited
            if a.immediate:
                immediate = [p for _, p in stream if not p["queued"]]
                assert immediate
                if name != "observe":
                    assert {p["supplied_word"] for p in immediate} == {0x0400, 0x0800}
            result = dict(
                windows=windows,
                deliveries=len(stream),
                inherited=len(inherited),
                queued=sum(p["queued"] for _, p in stream),
                immediate=sum(not p["queued"] for _, p in stream),
                report_ids=sorted(set(p["report_id"] for _, p in stream)),
            )
            if sym:
                end = sample(w, sym)
                result["guest"] = ram_oracle(src["guest"], end, stream)
                if name == "observe":
                    assert result["guest"]["digital_words"] == [0]
                    assert end["wpad"][4] == src["guest"]["wpad"][4]
                else:
                    assert result["guest"]["digital_words"] == [0x400, 0x800]
                    if a.queue_seam:
                        # The burst can complete DMA after the last guest WPAD scan.
                        step = w.call("step", dict(unit="frames", count=1))
                        assert step["status"] == "completed", step
                        end = sample(w, sym)
                        result["wpad_one_field_after_capture"] = list(end["wpad"])
                    assert (
                        end["wpad"][4] > src["guest"]["wpad"][4]
                        and end["wpad"][5] > src["guest"]["wpad"][5]
                    ), (end["wpad"], src["guest"]["wpad"])
            result["runtime"] = man["runtime"]
            result["index"] = str(index(folder, refs, manifests))
            results[name] = result
            if a.keep_archives:
                (work / (name + "-result.json")).write_text(
                    json.dumps(result, indent=2) + "\n"
                )
            print(
                name, len(stream), "deliveries", len(inherited), "inherited", flush=True
            )
            if name != "observe":
                refs_for_compare.append(result["index"])
    for result in results.values():
        entries = [
            json.loads(line) for line in Path(result["index"]).read_text().splitlines()
        ][1:]
        for win, entry in zip(result["windows"], entries, strict=True):
            verified = cli_json(
                cli,
                "verify-controller-polls",
                entry["bundle_path"],
                "--manifest-sha256",
                entry["manifest_sha256"],
            )
            win["input_sha256"] = verified["input_stream_sha256"]
    comparison = cli_json(cli, "compare-instruction-campaigns", *refs_for_compare)
    short_plan = (
        reject_short_plan(
            a, work, save, [entry for group in plans.values() for entry in group]
        )
        if a.check_short_plan
        else None
    )
    return dict(
        short_plan=short_plan,
        source_frame=src["frame"],
        source_queue=src["queue"],
        interrupt_hold=src.get("interrupt_hold"),
        save_sha256=save["sha256"],
        scopes=results,
        controller=comparison["first"]["controller_polls"],
        instruction_records=comparison["first"]["instruction_records"],
        dispatch_sha256=comparison["dispatch_sha256"],
    )


def run(a, work):
    a.system = "wii"
    cli = a.bin / "emucap"
    if a.resume_source:
        root = a.resume_source
        src = json.loads((root / "source.json").read_text())
        save = cli_json(cli, "inspect-dolphin-save", root / "save.bin")
    else:
        src = source(a, work)
        if a.keep_archives:
            (work / "source.json").write_text(json.dumps(src) + "\n")
        shutil.rmtree(work / "source")
        with launch(a, work / "calibrator") as (w, _):
            calibrate(w, work / "pending.bin", work / "save.bin")
        shutil.rmtree(work / "calibrator")
        save = cli_json(cli, "inspect-dolphin-save", work / "save.bin")
    return complete(a, work, src, save)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("content", "output"):
        ap.add_argument("--" + k, type=Path, required=True)
    for k in ("symbols", "native", "scratch", "resume-source"):
        ap.add_argument("--" + k, type=Path)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    ap.add_argument("--repo", type=Path, default=ROOT)
    ap.add_argument("--warmup", type=int, default=180)
    ap.add_argument("--queued", action="store_true")
    ap.add_argument("--check-short-plan", action="store_true")
    ap.add_argument("--immediate", action="store_true")
    ap.add_argument("--hold-fields", type=int, choices=range(1, 9), default=2)
    ap.add_argument("--queue-seam", action="store_true")
    ap.add_argument("--keep-archives", action="store_true")
    a = ap.parse_args()
    for k, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, k, v.resolve())
    a.output.mkdir(parents=True, exist_ok=False)
    if a.keep_archives:
        work = a.output / "work"
        work.mkdir()
        result = run(a, work)
    else:
        with tempfile.TemporaryDirectory(prefix="wii-acl-", dir=a.scratch) as d:
            result = run(a, Path(d))
    (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
