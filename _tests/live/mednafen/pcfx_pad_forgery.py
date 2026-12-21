"""Rehash changes to native transfer rows and latch counters before strict verification."""

import hashlib
import json
import shutil
import subprocess

from saturn_intback_forgery import toggle_decimal_digit


def check(cli, source, output):
    cases = {
        "cpu-frontier": (
            "pcfx_pad_transfer",
            {"kind": 0},
            "next_cpu_ordinal",
            "owner, index or clock",
        ),
        "read-lane": ("pcfx_pad_transfer", {"kind": 1}, "value", "returned bus value"),
        "protected-bits": (
            "pcfx_pad_transfer",
            {"kind": 0},
            "native_word",
            "protected mode bits",
        ),
        "inherited-latch": (
            "pcfx_pad_fence",
            {"closing": False},
            "latch_word",
            "saved input",
        ),
        "native-count": (
            "pcfx_pad_fence",
            {"closing": True},
            "reads",
            "fence counters",
        ),
    }
    failures = []
    for label, (cls, predicate, field, message) in cases.items():
        parent = output / ("rehashed-" + label)
        bundle = parent / source.name
        shutil.copytree(source, bundle)
        try:
            manifest_path = bundle / "manifest.json"
            manifest = json.loads(manifest_path.read_bytes())
            member = next(m for m in manifest["members"] if m["role"] == "events")
            events = bundle / member["path"]
            with events.open("r+b") as file:
                for line in iter(file.readline, b""):
                    if cls.encode() not in line:
                        continue
                    row = json.loads(line)
                    p = row["payload"]
                    if row["class"] != cls or any(
                        p[k] != v for k, v in predicate.items()
                    ):
                        continue
                    if label == "protected-bits":
                        p[field] ^= 0x1000
                    else:
                        p[field] = toggle_decimal_digit(p[field])
                    changed = json.dumps(row, separators=(",", ":")).encode() + b"\n"
                    assert len(line) == len(changed)
                    file.seek(-len(line), 1)
                    file.write(changed)
                    break
                else:
                    raise AssertionError("genuine PC-FX archive missing expected edge")
            with events.open("rb") as f:
                member["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
            manifest_path.write_text(json.dumps(manifest, separators=(",", ":")))
            cmd = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    hashlib.sha256(manifest_path.read_bytes()).hexdigest(),
                ],
                capture_output=True,
                text=True,
            )
            assert cmd.returncode and message in cmd.stderr, (label, cmd.stderr)
            failures.append(label)
        finally:
            shutil.rmtree(parent)
    return failures
