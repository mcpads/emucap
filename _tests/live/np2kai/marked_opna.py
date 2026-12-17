#!/usr/bin/env python3
"""Read an actual 86-board port from a generated HDI. Compare archives with guest RAM."""
import argparse
import json
import shutil
from pathlib import Path
import subprocess
import tempfile

from marked_dispatch import FRAME, OP, SAVED, calibrate, debug, fixture, index, launch

READ = "np2kai_opna_joy_read"
FENCE = "np2kai_opna_joy_fence"
FORMAT = "np2kai_opna_joy1_replay_v1"


def capture(w, args, work, fields, *, save=None, plan=None, fail=False):
    classes = [
        "frame_boundary",
        OP,
        SAVED if save else FRAME,
        READ,
        FENCE,
        "frame_completed",
    ]
    request = dict(
        origin="external_save_alignment" if save else "next_frame_boundary",
        frames=fields,
        event_classes=classes,
        output_root=str(work),
    )
    if save:
        request["save_start"] = save
    if plan is not None:
        request["poll_replay"] = dict(
            format=FORMAT, entries=[dict(selector=0, controller_word=v) for v in plan]
        )
    ref = debug(w, "record_window", request)
    path = Path(ref["bundle_path"])
    manifest = json.loads((path / "manifest.json").read_bytes())
    if fail:
        assert ref["integrity"] != "complete" and manifest["terminal"]["reason"]
        assert (
            ref["cleanup"]["hooks"] == "released"
            and w.call("status")["state"] == "frozen"
        )
        return manifest["terminal"]["reason"]
    assert ref["integrity"] == "complete", ref
    cli = args.bin / "emucap"
    receipt = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-controller-polls",
                path,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )
    rows = []
    stores = {}
    owner = None
    for file in sorted((path / "events").glob("*.ndjson")):
        with file.open() as stream:
            for line in stream:
                ev = json.loads(line)
                p = ev["payload"]
                if ev["class"] == OP:
                    owner = p
                if ev["class"] != READ:
                    continue
                assert (
                    owner
                    and p["pc"] == owner["pc"]
                    and p["owner_ordinal"] == owner["ordinal"]
                )
                if not args.content:
                    assert (
                        owner["instruction_bytes"] == "ec"
                        and (owner["edx"] & 0xFFFF) == p["port"] == 0x18A
                    )
                    assert p["reg15"] == 0
                assert (p["reg15"] & 0x40) == 0 and p["applied"] & 0xC0 == p[
                    "native"
                ] & 0xC0
                value = plan[len(rows)] if plan is not None else 0
                assert p["supplied_word"] == value and p["replayed"] == (
                    plan is not None
                )
                assert p["applied"] == (
                    (p["native"] & 0xC0) | value if plan is not None else p["native"]
                )
                stores[owner["ebx"] & 255] = p["applied"]
                rows.append(
                    [
                        ev["frame"],
                        ev["clock"]["tick"],
                        p["pc"],
                        p["native"],
                        p["applied"],
                    ]
                )
    assert receipt["polls"] == len(rows)
    if not args.content:
        ram = bytes.fromhex(
            w.call(
                "read_memory", dict(address=0x26000, length=256, memory_type="physical")
            )["hex"]
        )
        assert rows and all(ram[addr] == value for addr, value in stores.items())
    return ref, manifest, rows


def run(args, work):
    disk, fw = fixture(work)
    if args.content:
        shutil.copyfile(args.content, disk)
    else:
        code = work / "guest.bin"
        subprocess.run(
            [
                "nasm",
                "-f",
                "bin",
                args.repo / "adapters/np2kai/tests/opna-pad.asm",
                "-o",
                code,
            ],
            check=True,
        )
        with disk.open("r+b") as f:
            f.seek(4096)
            f.write(code.read_bytes())
    pending, final = work / "pending", work / "calibrated"
    with launch(args, work / "source", disk, fw) as w:
        w.speed({"mode": "unlimited"})
        w.call("step", dict(unit="frames", count=args.field))
        w.call("save_state", dict(path=str(pending), mark_external_origin=True))
        _, _, observed = capture(w, args, work, 2)
    with launch(args, work / "calibration", disk, fw) as w:
        assert calibrate(w, pending, final)["status"] == "calibrated"
    saved = json.loads(
        subprocess.check_output([args.bin / "emucap", "inspect-np2kai-save", final])
    )
    n = sum(r[0] == args.field for r in observed)
    if not args.content:
        assert 2 <= n < len(observed)
    plan = [(0x3E, 0x2F, 0x1F, 0x3F)[i % 4] for i in range(len(observed))]
    campaigns = []
    series = []
    for role, parts in (("split", [1, 1]), ("whole", [2])):
        refs = []
        windows = []
        rows = []
        with launch(args, work / role, disk, fw) as w:
            for i, span in enumerate(parts):
                part = plan if span == 2 else (plan[:n] if i == 0 else plan[n:])
                ref, m, reads = capture(
                    w, args, work, span, save=saved if i == 0 else None, plan=part
                )
                refs.append(ref)
                windows.append(m)
                rows.extend(reads)
            if role == "whole":
                short = (
                    capture(w, args, work, 2, save=saved, plan=plan[:-1], fail=True)
                    if plan
                    else None
                )
                long = capture(
                    w, args, work, 2, save=saved, plan=plan + [63], fail=True
                )
        series.append(rows)
        campaigns.append(index(work / role, refs, windows))
    assert series[0] == series[1]
    if not args.content:
        assert len(set(r[-1] for r in series[0])) > 1
    comparison = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "compare-instruction-campaigns", *campaigns]
        )
    )
    return dict(
        saved_frame=saved["alignment"]["saved_frame"],
        frame_reads=[n, len(plan) - n],
        observed=observed,
        replayed=series[0],
        cpu=comparison["first"]["instruction_records"],
        campaign=comparison["dispatch_sha256"],
        short_rejection=short,
        long_rejection=long,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "output", "core", "build-info", "content", "work"):
        p.add_argument("--" + k, required=k in ("repo", "bin", "output"), type=Path)
    p.add_argument("--field", type=int, default=520)
    a = p.parse_args()
    a.output.mkdir(parents=True, exist_ok=True)
    if a.work:
        a.work.mkdir(exist_ok=False)
        result = run(a, a.work.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="np2kai-86-") as d:
            result = run(a, Path(d).resolve())
    (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
