"""Re-seal same-length edits to the MCPX proof and first actual decoded opcode."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def verify(cli, ref):
    source = Path(ref["bundle_path"])
    assert (
        hashlib.sha256((source / "manifest.json").read_bytes()).hexdigest()
        == ref["manifest_sha256"]
    )
    for field, expected in [
        ("boot_proof", "differs from firmware identity"),
        ("block_hex", "first TCG decode differs"),
    ]:
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / "altered"
            shutil.copytree(source, target)
            manifest_path = target / "manifest.json"
            manifest = json.loads(manifest_path.read_bytes())
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                path = target / member["path"]
                lines = path.read_bytes().splitlines(keepends=True)
                for index, line in enumerate(lines):
                    event = json.loads(line)
                    payload = event["payload"]
                    if field not in payload:
                        continue
                    raw = bytearray.fromhex(payload[field])
                    byte = 80 if field == "boot_proof" else 24 + 28
                    raw[byte] ^= 1
                    old = payload[field].encode()
                    assert line.count(old) == 1
                    lines[index] = line.replace(old, raw.hex().encode())
                    break
                else:
                    continue
                updated = b"".join(lines)
                path.write_bytes(updated)
                member["sha256"] = hashlib.sha256(updated).hexdigest()
                break
            else:
                raise AssertionError(field)
            manifest_path.write_text(json.dumps(manifest, separators=(",", ":")))
            h = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
            proc = subprocess.run(
                [cli, "verify-instruction-trace", target, "--manifest-sha256", h],
                capture_output=True,
                text=True,
            )
            assert proc.returncode != 0 and expected in proc.stderr, (
                field,
                proc.stderr,
            )
