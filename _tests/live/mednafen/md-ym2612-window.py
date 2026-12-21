"""Prove a complete direct Z80-to-FM write stream across different window partitions."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
JOINT = runpy.run_path(str(HERE / "md-scheduler-recording.py"))
fixture = runpy.run_path(str(HERE / "md-z80-ym2612.py"))["fixture"]
EVENT = "md_z80_ym2612_write"
FENCE = EVENT + "_fence"


def read(results):
    writes = []
    spans = []
    frames = []
    for ref in results["bundles"]:
        cap = Path(ref["bundle_path"])
        cursors = []
        for segment in sorted((cap / "events").glob("*.ndjson")):
            for line in segment.open():
                e = json.loads(line)
                p = e["payload"]
                if e["class"] == FENCE:
                    cursors.append(p)
                if e["class"] == EVENT:
                    writes.append(p)
                    frames.append(e["frame"])
        assert len(cursors) == 2 and not cursors[0]["closing"] and cursors[1]["closing"]
        spans.append([p["ordinal"] for p in cursors])
    return writes, spans, frames


def negatives(cli, root):
    manifest = root / "manifest.json"
    original = manifest.read_bytes()
    m = json.loads(original)
    member = next(x for x in m["members"] if x["role"] == "events")
    path = root / member["path"]
    raw = path.read_bytes()
    results = {}
    try:
        for key, error in [
            ("missing", "count or order"),
            ("owner", "native Z80 owner"),
            ("counter", "closing write count"),
            ("resealed", "native YM2612 write digest"),
        ]:
            rows = [json.loads(l) for l in raw.splitlines()]
            if key == "counter":
                next(
                    e["payload"]
                    for e in rows
                    if e["class"] == FENCE and e["payload"]["closing"]
                )["ordinal"] += 1
            else:
                idx = next(
                    i
                    for i, e in enumerate(rows)
                    if e["class"] == EVENT and e["payload"]["stored"] == 129
                )
                p = rows[idx]["payload"]
                if key == "missing":
                    rows.pop(idx)
                    for i, e in enumerate(rows):
                        e["sequence"] = i
                elif key == "owner":
                    p["owner_ordinal"] += 1
                else:
                    p["data"] = p["stored"] = 130
            path.write_bytes(b"".join(JOINT["compact"](e) for e in rows))
            member["records"] = m["counters"]["events"] = len(rows)
            member["bytes"] = m["counters"]["bytes"] = path.stat().st_size
            member["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            manifest.write_bytes(JOINT["compact"](m).strip())
            r = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    root,
                    "--manifest-sha256",
                    hashlib.sha256(manifest.read_bytes()).hexdigest(),
                ],
                capture_output=True,
                text=True,
            )
            assert r.returncode and error in r.stderr, (key, r.stderr)
            results[key] = r.stderr.strip()
    finally:
        path.write_bytes(raw)
        manifest.write_bytes(original)
    return results


def exhausted(a, path, cart):
    path.mkdir()
    home = path / "home"
    bundles = path / "bundles"
    bundles.mkdir()
    w = JOINT["Witness"](
        path,
        JOINT["host_environment"](
            a.binary,
            EMUCAP_PORT=str(JOINT["free_port"]()),
            EMUCAP_REPO_ROOT=str(JOINT["ROOT"]),
            EMUCAP_EMU_HOME=str(home),
        ),
        a.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="md",
                content_path=str(cart),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        JOINT["verify_launch"](launch, a.binary)
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=1,
                    output_root=str(bundles),
                    event_classes=[
                        "frame_boundary",
                        *JOINT["VIEWS"]["joint"],
                        EVENT,
                        FENCE,
                        "frame_completed",
                    ],
                    limits={"max_events": 64},
                ),
            ),
        )
        checked = subprocess.run(
            [
                a.bin / "emucap",
                "verify-instruction-trace",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            capture_output=True,
            text=True,
        )
        assert (
            ref["integrity"] != "complete" and ref["dropped"] > 0 and checked.returncode
        ), ref
        return dict(
            integrity=ref["integrity"],
            dropped=ref["dropped"],
            rejected=checked.stderr.strip(),
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def run(a):
    a.output.mkdir()
    cart = a.output / "fm.md"
    expected = fixture(cart, True)

    def capture(name, path, frames, warm=0):
        return JOINT["session"](
            a,
            a.output / name,
            path,
            warm,
            "joint",
            frames,
            extra_classes=(EVENT, FENCE),
        )

    split = capture("split", cart, [1, 1])
    whole = capture("whole", cart, [2])
    w, spans, f = read(split)
    w2, spans2, f2 = read(whole)
    assert (
        spans == [[0, 79], [79, 79]] and spans2 == [[0, 79]] and f == f2 and w == w2
    ), (spans, spans2)
    for i, (row, expect) in enumerate(zip(w, expected, strict=True)):
        assert (
            row["pc"],
            row["address"],
            row["data"],
            row["latch"],
            row["kind"],
            row["stored"],
        ) == (
            *expect[:4],
            {"data": 2, "address_latch": 1}[expect[4]],
            256 if expect[5] is None else expect[5],
        )
        assert row["ordinal"] == i
    cli = a.bin / "emucap"
    comparison = json.loads(
        subprocess.check_output(
            [
                cli,
                "compare-instruction-campaigns",
                a.output / "split/campaign.jsonl",
                a.output / "whole/campaign.jsonl",
            ]
        )
    )
    for side in ("first", "second"):
        interval = comparison[side]["md_scheduler"]
        assert (
            interval["start"]["fm_writes"] == 0 and interval["end"]["fm_writes"] == 79
        )
    negative = negatives(cli, Path(whole["bundles"][0]["bundle_path"]))
    result = dict(
        native=split["host_build"],
        rom=hashlib.sha256(cart.read_bytes()).hexdigest(),
        comparison=comparison,
        spans=spans,
        whole=spans2,
        first=w[0],
        last=w[-1],
        negatives=negative,
        exhausted=exhausted(a, a.output / "exhausted", cart),
    )
    if a.retail:
        retail = capture("retail", a.retail.resolve(strict=True), [1], 6)
        retail_w, retail_spans, _ = read(retail)
        assert len(retail_w) > 64 and retail_spans == [[0, len(retail_w)]]
        result["retail"] = dict(
            spans=retail_spans,
            dispatches=sum(retail["counts"]),
            first=retail_w[0],
            last=retail_w[-1],
            manifest_sha256=retail["bundles"][0]["manifest_sha256"],
        )
    (a.output / "proof.json").write_text(json.dumps(result, indent=2) + "\n")
    if not a.keep:
        for name in ("split", "whole", "retail", "exhausted"):
            if (a.output / name).is_dir():
                shutil.rmtree(a.output / name)
        cart.unlink()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--retail", type=Path, help="Original Japanese Madou Monogatari I")
    p.add_argument("--keep", action="store_true")
    run(p.parse_args())
