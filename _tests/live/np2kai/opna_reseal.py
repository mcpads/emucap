#!/usr/bin/env python3
"""Recompute archive hashes after changing an OPNA read or its independent closing counter."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def sha(path):
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def verify(cli, bundle, digest):
    return subprocess.run([cli, "verify-controller-polls", bundle, "--manifest-sha256", digest],
                          capture_output=True, text=True)


def altered(source, destination, key):
    manifest = json.loads((source / "manifest.json").read_bytes())
    destination.mkdir(mode=0o700)
    matches = 0
    for member in manifest["members"]:
        old, new = source / member["path"], destination / member["path"]
        new.parent.mkdir(parents=True, exist_ok=True)
        if member["role"] != "events":
            shutil.copyfile(old, new)
            continue
        with old.open("rb") as original, new.open("xb") as changed:
            for line in original:
                if matches == 0 and b"np2kai_opna_joy_" in line:
                    row = json.loads(line)
                    payload = row["payload"]
                    if ((key == "owner_ordinal" and row["class"] == "np2kai_opna_joy_read") or
                        (key == "ordinal" and row["class"] == "np2kai_opna_joy_fence"
                         and payload["closing"])):
                        payload[key] += 1
                        line = json.dumps(row, separators=(",", ":")).encode() + b"\n"
                        matches += 1
                changed.write(line)
        member["sha256"] = sha(new)
        manifest["counters"]["bytes"] = member["bytes"] = new.stat().st_size
    assert matches == 1
    path = destination / "manifest.json"
    path.write_text(json.dumps(manifest, separators=(",", ":")))
    for item in destination.rglob("*"):
        item.chmod(0o700 if item.is_dir() else 0o600)
    return sha(path)


def run(cli, source, original_sha):
    verify(cli, source, original_sha).check_returncode()
    results = {}
    for field, reason in [("owner_ordinal", "OPNA publication coordinates differ"),
                          ("ordinal", "OPNA native publication fence mismatch")]:
        with tempfile.TemporaryDirectory(prefix="np2kai-opna-reseal-") as tmp:
            bundle = Path(tmp) / source.name
            seal = altered(source, bundle, field)
            result = verify(cli, bundle, seal)
            assert result.returncode and reason in result.stderr, result.stderr
            results[field] = dict(changed_manifest_sha256=seal, refusal=result.stderr.strip())
    return {"source_manifest_sha256": original_sha, "cases": results}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("manifest_sha256")
    args = parser.parse_args()
    print(json.dumps(run(args.cli.resolve(), args.bundle.resolve(), args.manifest_sha256), indent=2))
