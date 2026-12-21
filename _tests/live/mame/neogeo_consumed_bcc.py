#!/usr/bin/env python3
"""Qualify actually used MC68000 DBIN displacements on a self-modifying guest."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from neogeo_bcc_forgery import reject
import neogeo_saved_dispatch as native
import neogeo_controller_recording as fixture

WORDS = "neogeo_m68k_consumed_instruction"
BASE = 0x100800


def run(args, work):
    native.ROOT = fixture.ROOT = args.repo
    image = fixture.prepare_guest(args, work, script="neogeo_bcc_words.lua")
    with native.launch(args, work / "session") as (w, _):
        w.call("load_state", dict(path=str(image)))
        native.advance(w, w.call("status")["frame"] + 1)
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
    b = Path(ref["bundle_path"])
    seen = {}
    bsr = None
    for f in sorted((b / "events").glob("*.ndjson")):
        with f.open() as stream:
            for e in map(json.loads, stream):
                if e["class"] != WORDS:
                    continue
                p = e["payload"]
                off = p["pc"] - BASE
                if off in [2, 10, 14, 34]:
                    seen.setdefault((off, p["bcc_extension"]), p["ordinal"])
                if off == 30:
                    assert p["bcc_extension"] == 65536 and p["opcode"] == 0x6100
                    bsr = p["ordinal"]
    assert set(seen) == {(2, 4), (10, 4), (14, 4), (14, 6), (34, 0xFFDC)}, seen
    cmd = [
        args.cli,
        "lookup-neogeo-m68k-dispatch",
        b,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    request = [s for n in seen.values() for s in ("--ordinal", str(n))]
    report = json.loads(subprocess.check_output([*cmd, *request]))
    for (off, disp), r in zip(seen, report["dispatches"], strict=True):
        t = r["typed"]
        assert r["bytes_source"] == "mame_full_handler_ir_and_consumed_dbin"
        assert r["next"]["ordinal"] == r["at"]["ordinal"] + 1
        assert t["encoded_hex"] == f'{r["at"]["opcode"]:04x}{disp:04x}'
        target = t["static_control"]["direct_target"]["pc"]
        assert target == BASE + off + 2 + int.from_bytes(
            disp.to_bytes(2, "big"), "big", signed=True
        )
        if off == 2 or off == 10:
            assert t["conditional_branch"]["taken"] == (off == 2)
        assert r["next"]["pc"] == (BASE + 14 if off == 10 else target)
    assert bsr is not None
    no = subprocess.run([*cmd, "--ordinal", str(bsr)], capture_output=True, text=True)
    assert no.returncode and "extension words are absent" in no.stderr
    report["refused_bsr"] = bsr
    report["resealed_controls"] = [
        reject(args.cli, b, bsr, 65536, 65535),
        reject(args.cli, b, seen[(34, 0xFFDC)], 0xFFDC, 65536),
    ]
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=native.BIOS, required=True)
    for n in ["repo", "bin", "cli", "binary", "bios", "content", "hash-dir"]:
        parser.add_argument(
            "--" + n, type=Path, required=n not in ("binary", "hash-dir")
        )
    a = parser.parse_args()
    a.mode = "normal"
    with tempfile.TemporaryDirectory(prefix="neo-typed-bcc-") as tmp:
        print(json.dumps(run(a, Path(tmp)), indent=2))
