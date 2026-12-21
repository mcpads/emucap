"""Replace a qualified displacement or its unavailable marker and reseal the field."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def reject(
    cli,
    bundle,
    ordinal,
    before,
    after,
    *,
    event_class="neogeo_m68k_consumed_instruction",
    field="bcc_extension",
):
    # Both constants are five-digit integers, preserving class counters and file size.
    with tempfile.TemporaryDirectory() as tmp:
        copy = Path(tmp) / bundle.name
        shutil.copytree(bundle, copy)
        m = copy / "manifest.json"
        manifest = json.loads(m.read_bytes())
        for mem in manifest["members"]:
            if mem["role"] != "events":
                continue
            file = copy / mem["path"]
            with file.open("r+b") as f:
                for line in iter(f.readline, b""):
                    e = json.loads(line)
                    p = e["payload"]
                    if e["class"] == event_class and p["ordinal"] == ordinal:
                        assert p[field] == before
                        old = f'"{field}":{before}'.encode()
                        new = f'"{field}":{after}'.encode()
                        assert line.count(old) == 1 and len(old) == len(new)
                        f.seek(-len(line), 1)
                        f.write(line.replace(old, new))
                        break
                else:
                    continue
            with file.open("rb") as f:
                mem["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
            break
        else:
            raise AssertionError(ordinal)
        m.write_text(json.dumps(manifest, separators=(",", ":")))
        sha = hashlib.sha256(m.read_bytes()).hexdigest()
        v = subprocess.run(
            [cli, "verify-instruction-trace", copy, "--manifest-sha256", sha],
            text=True,
            capture_output=True,
        )
        assert v.returncode and "consumed branch displacement disagrees" in v.stderr, v
        return v.stderr.strip()
