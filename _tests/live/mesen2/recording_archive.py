"""Common exact pack/restore checks for private v2 recordings."""

import hashlib
import json
from pathlib import Path
import subprocess


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            sha.update(chunk)
    return sha.hexdigest()


def archive_round_trip(cli, root, bundle, manifest, record):
    archive = root / "capture.tar.zst"
    restored = root / "restored"
    restored.mkdir(mode=0o700)
    pin = record["manifest_sha256"]

    def run(*args):
        return json.loads(subprocess.check_output([cli, *args, "--manifest-sha256", pin]))

    packed = run("pack-recording", bundle, "--output", archive)
    unpacked = run("restore-recording", archive, "--output-root", restored)
    dest = Path(unpacked["path"])
    assert dest == restored / record["capture_id"]
    assert packed["manifest_sha256"] == unpacked["manifest_sha256"] == digest(dest / "manifest.json") == pin
    assert packed["integrity"] == unpacked["integrity"] == record["integrity"]
    assert packed["archive_bytes"] == unpacked["archive_bytes"] == archive.stat().st_size
    assert packed["members"] == unpacked["members"] == len(manifest["members"])
    total = (bundle / "manifest.json").stat().st_size
    for member in manifest["members"]:
        assert digest(dest / member["path"]) == member["sha256"] == digest(bundle / member["path"])
        total += member["bytes"]
    assert total == packed["expanded_bytes"] == unpacked["expanded_bytes"]
    receipt = dict(packed=packed, restored=unpacked, archive_sha256=digest(archive))
    (root / "archive.json").write_text(json.dumps(receipt, indent=2))
    return dest, receipt
