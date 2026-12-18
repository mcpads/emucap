"""Stage private save inputs and challenge CPU and controller receipts after resealing."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def stage_save(directory, save, *, name="origin.mss"):
    """Give each recording its own copy inside its existing MCP import root."""
    if name in ("", ".", "..") or Path(name).name != name:
        raise ValueError("expected a filename inside the recording directory")
    path = directory / name
    with Path(save).open("rb") as source, path.open("xb") as target:
        shutil.copyfileobj(source, target)
    return str(path)


def reject_changed_native_count(cli, ref, fence, counter):
    source = Path(ref["bundle_path"])
    with tempfile.TemporaryDirectory() as tmp:
        bundle = Path(tmp) / source.name
        copy_recording(source, bundle)
        manifest = bundle / "manifest.json"
        data = json.loads(manifest.read_bytes())
        (member,) = (m for m in data["members"] if m["role"] == "events")
        events = bundle / member["path"]
        changed = 0
        with (source / member["path"]).open("rb") as original, events.open("wb") as out:
            for line in original:
                event = json.loads(line)
                if event["class"] == fence and event["payload"]["closing"]:
                    event["payload"][counter] += 1
                    line = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    changed += 1
                out.write(line)
        assert changed == 1
        member["bytes"] = data["counters"]["bytes"] = events.stat().st_size
        member["sha256"] = sha(events)
        manifest.write_text(json.dumps(data, separators=(",", ":")))
        result = subprocess.run(
            [
                cli,
                "verify-instruction-trace",
                bundle,
                "--manifest-sha256",
                sha(manifest),
            ],
            capture_output=True,
            text=True,
        )
        assert result.returncode and "save" in result.stderr.lower(), result.stderr


def reject_changed_plan(cli, bundle):
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    plan = manifest["request"]["poll_replay"]
    with tempfile.TemporaryDirectory() as tmp:
        copy = Path(tmp) / bundle.name
        copy_recording(bundle, copy)
        plan["entries"][0]["controller_word"] ^= 1
        changed = copy / "manifest.json"
        changed.write_text(json.dumps(manifest, separators=(",", ":")))
        result = subprocess.run(
            [cli, "verify-controller-polls", copy, "--manifest-sha256", sha(changed)],
            capture_output=True,
            text=True,
        )
        assert result.returncode and "supplied replay differs" in result.stderr, (
            result.stderr
        )
