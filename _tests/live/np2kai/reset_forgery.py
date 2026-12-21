#!/usr/bin/env python3
"""Reseal contradictory PC-98 reset edges in a real independently pinned managed window."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
from marked_dispatch import launch
from reset_campaign import BLOCK, FRAME, image, ROOT


def public(cli, root, sha):
    ref = json.dumps(dict(bundle_path=str(root), manifest_sha256=sha)) + "\n"
    return subprocess.run(
        [cli, "verify-np2kai-reset-campaign", "--start", "493", "--frames", "1"],
        input=ref,
        text=True,
        capture_output=True,
    )


def change(source, folder, kind):
    target = folder / source.name
    shutil.copytree(source, target)
    m = json.loads((target / "manifest.json").read_bytes())
    (member,) = [v for v in m["members"] if v["role"] == "events"]
    event_path = target / member["path"]
    rows = [json.loads(x) for x in event_path.read_bytes().splitlines()]
    event = next(x for x in rows if x["class"] == FRAME)
    header = bytearray.fromhex(event["payload"]["header_le"])
    assert len(header) == 192
    edge = struct.unpack_from("<14Q", header, 80)
    if kind == "omit":
        header[72:] = bytes(8)
    elif kind == "cause":
        header[80 + 12 * 8] ^= 2
    elif kind == "target-clock":
        header[80 + 5 * 8] = 1
    elif kind == "owner":
        struct.pack_into("<Q", header, 80 + 9 * 8, edge[9] - 1)
    elif kind == "fetched-target":
        page = next(
            x
            for x in rows
            if x["class"] == BLOCK
            and x["clock"]["tick"]
            <= edge[1]
            < x["clock"]["tick"] + x["payload"]["rows"]
        )
        body = bytearray.fromhex(page["payload"]["rows_le"])
        body[(edge[1] - page["clock"]["tick"]) * 200 + 180] ^= 1
        page["payload"]["rows_le"] = body.hex()
    else:
        raise AssertionError(kind)
    event["payload"]["header_le"] = header.hex()
    data = b"".join(json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in rows)
    event_path.write_bytes(data)
    member["bytes"] = m["counters"]["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    raw = json.dumps(m, separators=(",", ":")).encode()
    (target / "manifest.json").write_bytes(raw)
    return target, hashlib.sha256(raw).hexdigest()


def run(args, work):
    disk, fw, _ = image(work, args.repo)
    folder = work / "cross"
    with launch(args, folder, disk, fw) as w:
        rev = w.call("status")["capability_revision"]
        assert w.call("step", dict(unit="frames", count=493))["status"] == "completed"
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=rev,
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=1,
                    event_classes=["frame_boundary", FRAME, BLOCK, "frame_completed"],
                    output_root=str(folder),
                    limits=dict(max_bytes=536870912, max_host_ms=120000),
                ),
            ),
        )
        src = Path(ref["bundle_path"])
        cli = args.cli or args.bin / "emucap"
        check = public(cli, src, ref["manifest_sha256"])
        assert check.returncode == 0, check.stderr
        errors = {}
        for kind, expectation in dict(
            omit="missing hardware reset",
            cause="coordinate or cause",
            owner="coordinate or cause",
            **{
                "target-clock": "coordinate or cause",
                "fetched-target": "incorrect first native reset dispatch",
            },
        ).items():
            with tempfile.TemporaryDirectory(dir=work) as dest:
                path, sha = change(src, Path(dest), kind)
                result = public(cli, path, sha)
                assert result.returncode and expectation in result.stderr, (
                    kind,
                    result.stderr,
                )
                errors[kind] = result.stderr.strip()
        return dict(
            manifest=ref["manifest_sha256"],
            receipt=json.loads(check.stdout.splitlines()[-1]),
            refusals=errors,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("repo", "bin", "core", "build-info", "output", "cli"):
        p.add_argument("--" + name, type=Path, required=name == "output")
    a = p.parse_args()
    a.repo = (a.repo or ROOT).resolve()
    a.bin = (a.bin or a.repo / "target/release").resolve()
    with tempfile.TemporaryDirectory(prefix="np2-reset-forgery-") as tmp:
        a.output.write_text(json.dumps(run(a, Path(tmp)), indent=2) + "\n")
