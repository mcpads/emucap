"""Reseal actual shared-CPU archives to exercise each independent native check."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402

from host_identity import file_digest


def controls(cli, original):
    reasons = {
        "missing": "shared service order differs",
        "owner": "differs from its decoded owner",
        "word": "native transfer hash",
        "global": "shared service order differs",
        "counter": "bus/CPU frontier mismatch",
        "digest": "native transfer hash",
        "cpu_ordinal": "local dispatch ordinal or clock differs",
    }
    return reseal(cli, original, reasons, mutate_shared)


def mutate_shared(rows, kind):
    i = next(i for i, r in enumerate(rows) if r["class"] == "saturn_shared_ram_access")
    p = rows[i]["payload"]
    if kind == "missing":
        del rows[i]
        for r in rows[i:]:
            r["sequence"] -= 1
    elif kind == "cpu_ordinal":
        next(
            r["payload"] for r in rows if r["class"] == "saturn_scheduler_instruction"
        )["local_ordinal"] += 1
    elif kind in ("counter", "digest"):
        f = next(
            r["payload"]
            for r in rows
            if r["class"] == "saturn_shared_ram_fence" and r["payload"]["closing"]
        )
        if kind == "counter":
            f["master_reads"] += 1
        else:
            f["native_sha256"] = "00" * 32
    else:
        p[
            {
                "owner": "owner_ordinal",
                "global": "next_dispatch",
                "word": "value",
            }[kind]
        ] ^= 1


def reseal(cli, original, reasons, mutate):
    with tempfile.TemporaryDirectory() as tmp:
        bundle = Path(tmp) / "bundle"
        copy_recording(original, bundle)
        manifest = bundle / "manifest.json"
        for kind, reason in reasons.items():
            m = json.loads((original / manifest.name).read_text())
            (member,) = [x for x in m["members"] if x["role"] == "events"]
            path = bundle / member["path"]
            rows = [
                json.loads(s)
                for s in (original / member["path"]).read_text().splitlines()
            ]
            mutate(rows, kind)
            data = b"".join(
                json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
            )
            path.write_bytes(data)
            member.update(sha256=file_digest(path), bytes=len(data), records=len(rows))
            m["counters"].update(bytes=len(data), events=len(rows))
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            proc = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    file_digest(manifest),
                ],
                capture_output=True,
                text=True,
            )
            assert proc.returncode and reason in proc.stderr, (kind, proc.stderr)
    return list(reasons)
