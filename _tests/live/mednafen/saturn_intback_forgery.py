"""Rehash edits to individual Saturn service rows without changing member or line sizes."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402


def toggle_decimal_digit(n):
    return n + 1 if n % 10 != 9 else n - 1


def check(cli, source, work):
    result = {}
    for label, reason in (
        ("owner", "owner, index or clock"),
        ("report", "OREG bytes"),
        ("oreg-address", "OREG bytes"),
        ("count", "counters"),
        ("phase", "physical selector, phase or native bus"),
    ):
        parent = work / ("forgery-" + label)
        target = parent / source.name
        copy_recording(source, target)
        try:
            mpath = target / "manifest.json"
            manifest = json.loads(mpath.read_bytes())
            member = next(m for m in manifest["members"] if m["role"] == "events")
            path = target / member["path"]
            with path.open("r+b") as f:
                for line in iter(f.readline, b""):
                    if b'"saturn_smpc_pad_' not in line:
                        continue
                    event = json.loads(line)
                    p = event["payload"]
                    if (
                        label == "count"
                        and event["class"] == "saturn_smpc_pad_fence"
                        and p["closing"]
                    ):
                        p["samples"] = toggle_decimal_digit(p["samples"])
                    elif event["class"] == "saturn_smpc_pad_event":
                        if label == "owner" and p["kind"] == 0:
                            p["next_cpu_ordinal"] = toggle_decimal_digit(
                                p["next_cpu_ordinal"]
                            )
                        elif label == "phase" and p["kind"] == 0:
                            p["selector"] = (p["selector"] + 1) % 4
                        elif label == "oreg-address" and p["kind"] == 1:
                            p["last_oreg"] = 4
                        elif label == "report" and p["kind"] == 1:
                            p["report_high"] = toggle_decimal_digit(p["report_high"])
                        else:
                            continue
                    else:
                        continue
                    changed = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    assert len(changed) == len(line)
                    f.seek(-len(line), 1)
                    f.write(changed)
                    break
                else:
                    raise AssertionError("no matching native event")
            with path.open("rb") as f:
                member["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
            mpath.write_text(json.dumps(manifest, separators=(",", ":")))
            run = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    target,
                    "--manifest-sha256",
                    hashlib.sha256(mpath.read_bytes()).hexdigest(),
                ],
                capture_output=True,
                text=True,
            )
            assert run.returncode and reason in run.stderr, run.stderr
            result[label] = run.stderr.strip()
        finally:
            shutil.rmtree(parent)
    return result
