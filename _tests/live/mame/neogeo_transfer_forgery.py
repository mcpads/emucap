"""Alter same-byte provenance and CPU frontier while preserving member lengths and hashes."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def check(cli, source):
    errors = {}
    for key, reason in [("submit_sequence", "sound read differs from last native application"),
                        ("actor_dispatch", "sound transfer names a different active CPU dispatch")]:
        with tempfile.TemporaryDirectory(prefix="neo-origin-") as tmp:
            folder = Path(tmp) / source.name
            shutil.copytree(source, folder)
            path = folder / "manifest.json"
            manifest = json.loads(path.read_bytes())
            issues = {}
            found = False
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                chunk = folder / member["path"]
                with chunk.open("r+b") as fh:
                    for raw in iter(fh.readline, b""):
                        event = json.loads(raw)
                        if event["class"] != "neogeo_sound_transfer":
                            continue
                        p = event["payload"]
                        if p["channel"] != 0:
                            continue
                        if p["operation"] == 0:
                            issues.setdefault(p["value"], []).append(p["sequence"])
                        if p["operation"] != 2 or p["actor"] != 2:
                            continue
                        value = p[key]
                        candidates = (issues.get(p["value"], []) if key == "submit_sequence"
                                      else [value - 1])
                        earlier = next((n for n in reversed(candidates)
                                        if 0 <= n < value and len(str(n)) == len(str(value))), None)
                        if earlier is None:
                            continue
                        p[key] = earlier
                        changed = json.dumps(event, separators=(",", ":")).encode()+b"\n"
                        assert len(changed) == len(raw)
                        fh.seek(-len(raw), 1)
                        fh.write(changed)
                        found = True
                        break
                if found:
                    with chunk.open("rb") as f:
                        member["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
                    break
            assert found, key
            path.write_text(json.dumps(manifest, separators=(",", ":")))
            result = subprocess.run([cli,"verify-instruction-trace",folder,"--manifest-sha256",
                                     hashlib.sha256(path.read_bytes()).hexdigest()],
                                    text=True,capture_output=True)
            assert result.returncode and reason in result.stderr, (key,result.stderr)
            errors[key] = result.stderr.strip()
    return errors
