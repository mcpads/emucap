#!/usr/bin/env python3
"""Verify a real Madou A.R.S. floppy byte span against a strict MAME dispatch."""

import argparse
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path

import pc98_recording as recording

GAME_SHA = "42113b22b028ce31c6319f301e29fdfc90ce27a91855d9e082547b1e229965fc"
DATA_SHA = "94d346dfdf793589f2630026770045ef6a25783112d896486e68d9d364e05281"
SPAN_SHA = "e65dd113daa897ec48090433a577c6fe1d02c3e5ed2984010fe848049a524fb4"
DISK_OFFSET, LINEAR_PC, COUNT = 62510, 110702, 32
MOV_SP_PC = 0x1B080


def contiguous_fetch(bundle, expected):
    """Require successive native ordinals and adjacent PCs, including partial end rows."""
    observed = bytearray()
    epoch = ordinal = next_pc = selected = None
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as stream:
            for event in map(json.loads, stream):
                if event["class"] != recording.OP:
                    continue
                row = event["payload"]
                pc = row["pc"]
                word = bytes.fromhex(row["instruction_bytes"])
                full = row["fetched_mask"] == (1 << len(word)) - 1
                if not full or (row["epoch"], row["ordinal"], pc) != (
                    epoch,
                    ordinal,
                    next_pc,
                ):
                    observed.clear()
                    selected = None
                if not full:
                    continue
                if not observed and not pc <= LINEAR_PC < pc + len(word):
                    continue
                start = max(0, LINEAR_PC - pc)
                observed.extend(word[start : start + COUNT - len(observed)])
                if pc == MOV_SP_PC:
                    selected = row
                epoch, ordinal, next_pc = (
                    row["epoch"],
                    row["ordinal"] + 1,
                    pc + len(word),
                )
                if len(observed) == COUNT:
                    assert bytes(observed) == expected and selected
                    return selected
    raise AssertionError("missing complete contiguous native floppy-code span")


def check(args, work):
    images = [p.read_bytes() for p in (args.content, args.second)]
    assert [hashlib.sha256(b).hexdigest() for b in images] == [GAME_SHA, DATA_SHA]
    span = images[0][DISK_OFFSET : DISK_OFFSET + COUNT]
    assert hashlib.sha256(span).hexdigest() == SPAN_SHA
    assert (
        images[0].find(span) == DISK_OFFSET
        and images[0].find(span, DISK_OFFSET + 1) == -1
    )
    assert images[1].find(span) == -1
    recording.ROOT = args.repo.resolve()
    args.expect_disk_code, args.binary, args.bridge, args.start_frame = (
        True,
        None,
        None,
        750,
    )
    d = work / "live"
    result = recording.run(args, d, args.content, args.second, [1])
    scope, ref = map(json.loads, (d / "campaign.jsonl").read_text().splitlines())
    assert (scope["f_start"], scope["f_end"]) == (750, 751)
    row = contiguous_fetch(Path(ref["bundle_path"]), span)
    offset = DISK_OFFSET + MOV_SP_PC - LINEAR_PC
    assert row["instruction_bytes"] == images[0][offset : offset + 3].hex() == "bc9a02"
    cmd = [
        args.cli,
        "lookup-pc98-dispatch",
        ref["bundle_path"],
        "--manifest-sha256",
        ref["manifest_sha256"],
        "--ordinal",
    ]
    answer = json.loads(subprocess.check_output([*cmd, str(row["ordinal"])]))
    t, n = answer["typed"], answer["next"]
    assert (
        t["encoded_hex"] == row["instruction_bytes"] and t["profile"] == "i386-code16"
    )
    assert t["static_control"]["fallthrough"] == {k: n[k] for k in ("cs", "eip")}
    assert n["ordinal"] == row["ordinal"] + 1 and n["pc"] == MOV_SP_PC + 3
    assert any(
        c["register"] == "esp" and c["before"] == row["esp"] and c["after"] == 0x29A
        for c in answer["register_changes_to_next_boundary"]
    )
    bad = subprocess.run([*cmd, str(2**64 - 1)], capture_output=True, text=True)
    assert bad.returncode and "ordinal outside" in bad.stderr
    return dict(
        runtime=result["campaign"]["runtime"],
        scope=scope,
        span_sha256=SPAN_SHA,
        span_file_offset=DISK_OFFSET,
        span_linear_pc=LINEAR_PC,
        span_bytes=COUNT,
        instruction_file_offset=offset,
        typed=answer,
        rejected=bad.stderr.strip(),
        claim="Contiguous fetched bytes match one offset across both original disks; the last RAM writer is unknown.",
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=recording.ROOT)
    p.add_argument("--bin", type=Path, default=recording.ROOT / "target/release")
    p.add_argument("--cli", type=Path, default=recording.ROOT / "target/release/emucap")
    p.add_argument("--content", type=Path, required=True, help="Arle Game disk HDM")
    p.add_argument("--second", type=Path, required=True, help="Arle Data disk HDM")
    p.add_argument("--rompath", required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(check(args, Path(tmp)), indent=2))
