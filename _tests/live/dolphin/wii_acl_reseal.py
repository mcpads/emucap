#!/usr/bin/env python3
"""Rehash an altered inherited report and verify its link to the source save."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def verify(cli, operation, *args, reject=False):
    result = subprocess.run([cli, operation, *args], capture_output=True, text=True)
    if reject:
        assert result.returncode and "inherited report differs from marked queue" in result.stderr, result.stderr
        return result.stderr.strip()
    result.check_returncode()
    return json.loads(result.stdout)


def alter(source, folder):
    manifest = json.loads((source / "manifest.json").read_bytes())
    (member,) = [m for m in manifest["members"] if m["role"] == "events"]
    path = folder / member["path"]
    path.parent.mkdir(parents=True)
    for m in manifest["members"]:
        if m != member:
            dest = folder / m["path"]
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / m["path"], dest)
    changed = None
    with (source / member["path"]).open("rb") as original, path.open("xb") as out:
        for line in original:
            if changed is None and b'dolphin_wii_acl_publication' in line:
                row = json.loads(line)
                p = row["payload"]
                if p["inherited"]:
                    for key in ("native_report_hex", "applied_report_hex"):
                        value = bytearray.fromhex(p[key])
                        value[2] ^= 0x40  # A protected bit outside the replay mask.
                        p[key] = value.hex()
                    line = json.dumps(row, separators=(",", ":")).encode() + b"\n"
                    changed = p["source_ordinal"]
            out.write(line)
    assert changed is not None, "expected a delivered packet from the marked queue"
    member["sha256"] = digest(path)
    manifest["counters"]["bytes"] = member["bytes"] = path.stat().st_size
    target = folder / "manifest.json"
    target.write_text(json.dumps(manifest, separators=(",", ":")))
    for item in (folder, *folder.rglob("*")):
        item.chmod(0o700 if item.is_dir() else 0o600)
    return digest(target), changed


def run(cli, source, campaign=None):
    file = source / "manifest.json"
    verify(cli, "verify-controller-polls", source, "--manifest-sha256", digest(file))
    with tempfile.TemporaryDirectory(prefix="dolphin-hid-reseal-") as tmp:
        folder = Path(tmp) / source.name
        sha, ordinal = alter(source, folder)
        if campaign is None:
            reason = verify(cli, "verify-controller-polls", folder, "--manifest-sha256", sha, reject=True)
        else:
            verify(cli, "verify-controller-polls", folder, "--manifest-sha256", sha)
            verify(cli, "verify-instruction-campaign", campaign)
            rows = [json.loads(line) for line in campaign.read_text().splitlines()]
            matches = 0
            for ref in rows[1:]:
                path = (campaign.parent / ref["bundle_path"]).resolve(strict=True)
                if path == source:
                    ref.update(bundle_path=str(folder), manifest_sha256=sha)
                    matches += 1
                else:
                    ref["bundle_path"] = str(path)
            assert matches == 1
            index = Path(tmp) / "altered.ndjson"
            index.write_text("".join(json.dumps(r) + "\n" for r in rows))
            reason = verify(cli, "verify-instruction-campaign", index, reject=True)
        return {"source_manifest_sha256": digest(file), "altered_manifest_sha256": sha,
                "source_ordinal": ordinal, "rejection": reason, "campaign": campaign is not None}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("--campaign", type=Path)
    args = parser.parse_args()
    print(json.dumps(run(args.cli.resolve(), args.source.resolve(), args.campaign), indent=2))
