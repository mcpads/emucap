"""Recompute archive integrity after changing actual NGP controller observations."""

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from host_identity import file_digest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402


def verify_rejections(binary, original):
    cases = [
        ("owner_ordinal", "owner, clock or sequence"),
        ("operand_address", "port range"),
        ("controller_word", "differs from replay plan"),
        ("native_word", "native hash differs"),
        ("omit_read", "owner, clock or sequence"),
        ("closing_hash", "native hash differs"),
        ("closing_count", "native hash differs"),
    ]
    with tempfile.TemporaryDirectory(prefix="ngp-port-reseal-") as tmp:
        bundle = Path(tmp) / "bundle"
        copy_recording(original, bundle)
        manifest = bundle / "manifest.json"
        original_manifest = json.loads(manifest.read_bytes())
        for field, reason in cases:
            m = copy.deepcopy(original_manifest)
            (member,) = [v for v in m["members"] if v["role"] == "events"]
            path = bundle / member["path"]
            rows = [
                json.loads(line)
                for line in (original / member["path"]).read_bytes().splitlines()
            ]
            i = next(
                i
                for i, r in enumerate(rows)
                if r["class"] == "ngp_controller_port_read"
            )
            if field == "omit_read":
                del rows[i]
                for row in rows[i:]:
                    row["sequence"] -= 1
            elif field.startswith("closing_"):
                fence = next(
                    r["payload"]
                    for r in rows
                    if r["class"] == "ngp_controller_port_fence"
                    and r["payload"]["closing"]
                )
                if field == "closing_hash":
                    h = fence["native_sha256"]
                    fence["native_sha256"] = format(int(h[0], 16) ^ 1, "x") + h[1:]
                else:
                    fence["ordinal"] -= 1
            else:
                rows[i]["payload"][field] ^= 1
            content = b"".join(
                json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
            )
            path.write_bytes(content)
            member.update(
                sha256=file_digest(path), bytes=len(content), records=len(rows)
            )
            m["counters"].update(bytes=len(content), events=len(rows))
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            proc = subprocess.run(
                [
                    binary,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    file_digest(manifest),
                ],
                text=True,
                capture_output=True,
            )
            assert proc.returncode and reason in proc.stderr, (field, proc.stderr)
    return [name for name, _ in cases]
