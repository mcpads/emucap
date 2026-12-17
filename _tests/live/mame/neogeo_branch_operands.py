#!/usr/bin/env python3
"""Qualify actually used MC68000 DBIN displacements on a BSR.W stack and DBcc guest."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from neogeo_bcc_forgery import reject
import neogeo_saved_dispatch as native
import neogeo_controller_recording as fixture

WORDS = "neogeo_m68k_branch_instruction"
BASE = 0x100800


def stock_report(args, ref):
    bundle = Path(ref["bundle_path"])
    picks = {}
    counts = {"bsr": 0, "dbcc": 0}
    for f in sorted((bundle / "events").glob("*.ndjson")):
        for e in map(json.loads, f.read_text().splitlines()):
            if e["class"] != WORDS:
                continue
            p = e["payload"]
            ir = p["opcode"]
            kind = "bsr" if ir == 0x6100 else "dbcc" if ir & 0xF0F8 == 0x50C8 else None
            if kind:
                counts[kind] += 1
                picks.setdefault((kind, p["partial_operand"]), p["ordinal"])
    cmd = [
        args.cli,
        "verify-instruction-trace",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    proof = json.loads(subprocess.check_output(cmd))
    observed = []
    if picks:
        cmd[1] = "lookup-neogeo-m68k-dispatch"
        observed = json.loads(
            subprocess.check_output(
                [*cmd, *[arg for n in picks.values() for arg in ("--ordinal", str(n))]]
            )
        )["dispatches"]
    return dict(
        runtime=json.loads((bundle / "manifest.json").read_bytes())["runtime"],
        frame=args.stock_frame,
        counts=counts,
        manifest_sha256=ref["manifest_sha256"],
        instruction_records=proof["instruction_records"],
        observed=observed,
    )


def run(args, work):
    native.ROOT = fixture.ROOT = args.repo
    image = (
        None
        if args.stock_frame is not None
        else fixture.prepare_guest(args, work, script="neogeo_branch_guest.lua")
    )
    with native.launch(args, work / "session") as (w, _):
        if image is not None:
            w.call("load_state", dict(path=str(image)))
        at = w.call("status")["frame"] + 1 if image else args.stock_frame
        native.advance(w, at)
        cap = w.call("status")
        assert WORDS in {c["id"] for c in cap["recording_capability"]["event_classes"]}
        req = dict(
            frames=1,
            origin="next_frame_boundary",
            event_classes=["frame_boundary", WORDS, native.FENCE, "frame_completed"],
            output_root=str(work),
            limits={"max_host_ms": 60000},
        )
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=cap["capability_revision"],
                arguments=req,
            ),
        )
        assert ref["dropped"] == 0 and ref["integrity"] == "complete", ref
        if image is None:
            return stock_report(args, ref)
        ram_base = 0 if args.system == "neogeo_cd" else 0x100000
        stack_copy = w.call(
            "read_memory",
            dict(memory_type="ram", address=BASE + 0x100 - ram_base, length=4),
        )["hex"]
        assert stack_copy == "00100812", stack_copy
    b = Path(ref["bundle_path"])
    picks = {}
    counts = {"bsr_full": 0, "bsr_partial": 0}
    previous = None
    for f in sorted((b / "events").glob("*.ndjson")):
        with f.open() as stream:
            for event in map(json.loads, stream):
                if event["class"] != WORDS:
                    continue
                p = event["payload"]
                if previous is not None:
                    pc = previous["pc"] - BASE
                    expected = {6: 8, 10: 0xFFFE, 14: 8}
                    if pc in expected:
                        assert previous["branch_extension"] == expected[pc]
                        assert (
                            p["sr"] == previous["sr"]
                            and p["ordinal"] == previous["ordinal"] + 1
                        )
                        if pc == 14:
                            key = (
                                "bsr_partial"
                                if previous["partial_operand"]
                                else "bsr_full"
                            )
                            counts[key] += 1
                            assert (
                                p["pc"] == BASE + 24 and p["a7"] == previous["a7"] - 4
                            )
                        elif pc == 6:
                            key = "dbt"
                            assert p["pc"] == BASE + 10 and p["d1"] == previous["d1"]
                        else:
                            key = f"dbf_{previous['d1'] & 0xFFFF}"
                            assert p["d1"] == (
                                0x12340000 | ((previous["d1"] - 1) & 0xFFFF)
                            )
                            assert p["pc"] == BASE + (
                                14 if p["d1"] & 0xFFFF == 0xFFFF else 10
                            )
                        picks.setdefault(key, previous["ordinal"])
                    if pc == 24:
                        assert p["d3"] == BASE + 18
                    if pc == 32:
                        assert p["pc"] == BASE + 18 and p["a7"] == previous["a7"] + 4
                previous = p
    assert {"bsr_full", "bsr_partial", "dbt", "dbf_0", "dbf_1", "dbf_2"} <= picks.keys(), picks
    cmd = [
        args.cli,
        "lookup-neogeo-m68k-dispatch",
        b,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    cli = json.loads(
        subprocess.check_output(
            [*cmd, *[x for n in picks.values() for x in ("--ordinal", str(n))]]
        )
    )
    for k, r in zip(picks, cli["dispatches"], strict=True):
        assert (
            r["branch_boundary"]["next_dispatch"]["matches"]
            and r["typed"]["byte_len"] == 4
        )
        assert ("resumed" in r["bytes_source"]) == (k == "bsr_partial")
    rejected = reject(
        args.cli,
        b,
        picks["dbf_0"],
        65534,
        65536,
        event_class=WORDS,
        field="branch_extension",
    )
    return dict(
        counts=counts,
        rejected_missing_dbf=rejected,
        ordinals=picks,
        guest_stack_copy=stack_copy,
        typed=cli,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=native.BIOS, required=True)
    for n in ["repo", "bin", "cli", "binary", "bios", "content", "hash-dir"]:
        parser.add_argument(
            "--" + n, type=Path, required=n not in ("binary", "hash-dir")
        )
    parser.add_argument("--stock-frame", type=int)
    a = parser.parse_args()
    a.mode = "normal"
    with tempfile.TemporaryDirectory(prefix="neo-typed-branch-") as tmp:
        print(json.dumps(run(a, Path(tmp)), indent=2))
