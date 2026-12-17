#!/usr/bin/env python3
"""Verify post-render stock R4300 VI intervals with two encodings and two cold partitions."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from compact_rows import BLOCK, RAW
from dispatch_recording import ROOT, Witness, campaign, free_port
from instruction_block import decoded_rows

PROFILE = "rsp_lle_vi_repeatable"
ORIGIN = "next_vertical_interrupt"
FENCE = "n64_r4300_vi_fence"
STOCK_SHA256 = "b5fe9d650a67091c97838386f5102ad94c79232240f9c5bcc72334097d76224c"


def logical_rows(event):
    if event["class"] == BLOCK:
        yield from decoded_rows(event, 171)
    else:
        p = event["payload"]
        state = struct.pack(
            "<4I34Q32I32Q3I",
            p["pc"],
            p["physical_address"],
            p["opcode"],
            p["delay_slot"],
            *(p[f"r{i}"] for i in range(32)),
            p["hi"],
            p["lo"],
            *(p[f"cp0_{i}"] for i in range(32)),
            *(p[f"f{i}"] for i in range(32)),
            p["fcr0"],
            p["fcr31"],
            p["llbit"],
        )
        yield p["ordinal"], event["clock"]["tick"], state


def position(w):
    s = w.call("get_state")
    return dict(
        vi=s["vi_count"], rendered=s["frame"], next=s["last_dispatch"]["ordinal"] + 1
    )


def check_window(cli, ref, cls, before, after, sha):
    bundle = Path(ref["bundle_path"])
    proof = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                bundle,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )
    coverage = proof["producer_coverage"]
    assert coverage["status"] == "native_ordinals"
    assert (proof["origin"], proof["f_start"], proof["f_end"]) == (
        ORIGIN,
        before["vi"],
        after["vi"],
    )
    assert (coverage["first_ordinal"], coverage["end_ordinal_exclusive"]) == (
        before["next"],
        after["next"],
    )
    assert ref["integrity"] == "complete" and ref["dropped"] == 0
    assert before["rendered"] == after["rendered"] == 1
    ordinal = before["next"]
    fences = []
    per_vi = {i: 0 for i in range(before["vi"], after["vi"])}
    for part in sorted((bundle / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                e = json.loads(line)
                if e["class"] == FENCE:
                    p = e["payload"]
                    assert p["ordinal"] == ordinal
                    fences.append(
                        (p["closing"], p["ordinal"], e["clock"]["tick"], e["frame"])
                    )
                if e["class"] == cls:
                    for n, t, cells in logical_rows(e):
                        assert n == ordinal and len(cells) == 684
                        sha.update(struct.pack("<3Q", e["frame"], n, t))
                        sha.update(cells)
                        ordinal += 1
                        per_vi[e["frame"]] += 1
    assert (
        ordinal == after["next"]
        and ordinal - before["next"] == proof["instruction_records"]
    )
    assert [f[:2] for f in fences] == [(False, before["next"]), (True, after["next"])]
    assert [f[3] for f in fences] == [before["vi"], after["vi"] - 1]
    assert fences[0][2] <= fences[1][2]
    assert set(per_vi.values()) == {872}, per_vi
    return dict(
        before=before, after=after, records=proof["instruction_records"], fences=fences
    )


def run(a, out, cls, parts, negative=False):
    out.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    for key in ("EMUCAP_M64P_BIN", "EMUCAP_M64P_ROOT", "EMUCAP_N64_RSP_LLE"):
        env.pop(key, None)
    if a.adapter:
        env["EMUCAP_M64P_BIN"] = str(a.adapter)
    w = Witness(out, env, a.bin / "emucap-mcp")
    session = None
    cli = a.bin / "emucap"
    try:
        w.process.initialize()
        session = w.launch_frozen("n64", a.rom, execution_profile=PROFILE)
        status = w.call("status")
        revision = status["capability_revision"]
        classes = ["frame_boundary", cls, FENCE, "frame_completed"]
        assert set(classes) <= {
            v["id"] for v in status["recording_capability"]["event_classes"]
        }
        step = w.call("step", dict(unit="vertical_interrupts", count=15))
        assert step["vi_count"] == 15 and step["frame"] == 1, step
        before = position(w)

        def args(frames, origin=ORIGIN, limit=None):
            bounds = {"max_host_ms": 120000}
            if limit is not None:
                bounds["max_events"] = limit
            return dict(
                operation="record_window",
                known_capability_revision=revision,
                arguments=dict(
                    origin=origin,
                    frames=frames,
                    limits=bounds,
                    event_classes=classes,
                    output_root=str(out),
                ),
            )

        if negative:
            err, failed = w.call_result("debug", args(1, origin="next_frame_boundary"))
            assert failed and before == position(w), err
            limited = w.call("debug", args(1, limit=4))
            assert limited["integrity"] != "complete", limited
            bad = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    limited["bundle_path"],
                    "--manifest-sha256",
                    limited["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert bad.returncode
            after_limit = position(w)
            if after_limit["vi"] == before["vi"]:
                w.call("step", dict(unit="vertical_interrupts", count=1))
            before = position(w)
        sha = hashlib.sha256()
        refs = []
        intervals = []
        for count in parts:
            ref = w.call("debug", args(count))
            after = position(w)
            assert after["vi"] == before["vi"] + count, after
            intervals.append(check_window(cli, ref, cls, before, after, sha))
            refs.append(ref)
            before = after
        receipt = campaign(cli, out, refs)
        assert receipt["instruction_records"] == sum(x["records"] for x in intervals)
        runtime = receipt["runtime"]
        assert runtime["execution_profile"]["id"] == "mupen64plus_rsp_lle_vi_repeatable"
        assert runtime["content"]["sha256"] == STOCK_SHA256
        return dict(
            digest=sha.hexdigest(),
            count=sum(x["records"] for x in intervals),
            intervals=intervals,
            chain_sha256=receipt["chain_sha256"],
            launch_id=session["launch_id"],
            runtime=receipt["runtime"],
            **(dict(cutoff=limited["integrity"], rejected=err) if negative else {}),
        )
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--rom", type=Path)
    p.add_argument(
        "--adapter",
        type=Path,
        help="explicit candidate adapter binary; omit for default discovery",
    )
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.rom = (
        a.rom
        or a.repo
        / "adapters/mupen64plus/work/mupen64plus-bundle-src-2.6.0/test/m64p_test_rom.v64"
    )
    assert hashlib.sha256(a.rom.read_bytes()).hexdigest() == STOCK_SHA256
    results = {}
    with tempfile.TemporaryDirectory(prefix="n64-vi-archives-") as tmp:
        scratch = Path(tmp)
        for name, cls in [("raw", RAW), ("packed", BLOCK)]:
            for suffix, parts in [("split", [1, 2]), ("whole", [3])]:
                key = name + "-" + suffix
                results[key] = run(a, scratch / key, cls, parts)
            compared = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "compare-instruction-campaigns",
                        scratch / (name + "-split") / "campaign.jsonl",
                        scratch / (name + "-whole") / "campaign.jsonl",
                    ],
                )
            )
            for suffix in ("split", "whole"):
                results[name + "-" + suffix]["strict_comparison_sha256"] = compared[
                    "dispatch_sha256"
                ]
        assert len({r["launch_id"] for r in results.values()}) == 4
        assert len({(r["count"], r["digest"]) for r in results.values()}) == 1
        assert results["raw-whole"]["count"] > 0
        results["recovery"] = run(a, scratch / "recovery", RAW, [1], True)
    a.output.write_text(
        json.dumps(
            dict(
                rom_sha256=hashlib.sha256(a.rom.read_bytes()).hexdigest(), runs=results
            ),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
