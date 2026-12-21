"""Reseal a continuation that is individually valid but inherits the wrong shoulder line."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402


def reject_cross_window(cli, index, dest):
    refs = [json.loads(l) for l in index.read_text().splitlines()]
    assert len(refs) == 3
    source = Path(refs[2]["bundle_path"])
    target = dest / source.name
    copy_recording(source, target)
    try:
        manifest = target / "manifest.json"
        m = json.loads(manifest.read_bytes())
        mem = next(v for v in m["members"] if v["role"] == "events")
        p = target / mem["path"]
        changed = set()
        with p.open("r+b") as f:
            for line in iter(f.readline, b""):
                if b'"saturn_smpc_pad_' not in line:
                    continue
                e = json.loads(line)
                payload = e["payload"]
                if e["class"] == "saturn_smpc_pad_fence" and not payload["closing"]:
                    assert payload["stage"] == 3
                    payload["packed"] ^= 8
                    changed.add("opening")
                elif e["class"] == "saturn_smpc_pad_event" and payload["kind"] == 1:
                    payload["report_low"] ^= 8
                    changed.add("report")
                else:
                    continue
                new = json.dumps(e, separators=(",", ":")).encode() + b"\n"
                assert len(new) == len(line)
                f.seek(-len(line), 1)
                f.write(new)
                f.seek(0, 1)
        assert changed == {"opening", "report"}
        with p.open("rb") as f:
            mem["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        sha = hashlib.sha256(manifest.read_bytes()).hexdigest()
        subprocess.run(
            [cli, "verify-instruction-trace", target, "--manifest-sha256", sha],
            stdout=subprocess.DEVNULL,
            check=True,
        )
        refs[2] = {"bundle_path": str(target), "manifest_sha256": sha}
        altered = dest / "changed.jsonl"
        altered.write_text("".join(json.dumps(r) + "\n" for r in refs))
        r = subprocess.run(
            [cli, "verify-instruction-campaign", altered],
            capture_output=True,
            text=True,
        )
        assert (
            r.returncode
            and "Saturn INTBACK phase or native counters differ at campaign seam"
            in r.stderr
        ), r.stderr
        return r.stderr.strip()
    finally:
        shutil.rmtree(target)
