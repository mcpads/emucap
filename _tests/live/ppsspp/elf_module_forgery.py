"""Check native loader identity at both fences and against the hashed ELF headers."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def check(cli, source, image, address):
    cases = {
        "closing_bias": "primary module changed before the closing fence",
        "source_offset": "native load segment differs from the ELF program header",
        "media": "PSP loader image differs from launch identity",
    }
    for name, expected in cases.items():
        with tempfile.TemporaryDirectory(prefix="psp-module-fence-") as d:
            bundle = Path(d) / source.name
            shutil.copytree(source, bundle)
            path = bundle / "manifest.json"
            manifest = json.loads(path.read_bytes())
            member = next(m for m in manifest["members"] if m["role"] == "events")
            events = bundle / member["path"]
            changed = 0
            with events.open("r+b") as stream:
                for line in iter(stream.readline, b""):
                    event = json.loads(line)
                    if event["class"] != "psp_allegrex_module_launch_fence":
                        continue
                    p = event["payload"]
                    if name == "source_offset":
                        raw = bytearray.fromhex(p["segments_le"])
                        raw[8] ^= 1
                        p["segments_le"] = raw.hex()
                    elif name == "media":
                        p["content_sha256"] = "0" * 64
                    elif p["closing"]:
                        p["load_bias"] ^= 4
                    else:
                        continue
                    data = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    assert len(data) == len(line)
                    stream.seek(-len(line), 1)
                    stream.write(data)
                    changed += 1
                assert changed == (1 if name == "closing_bias" else 2)
                stream.seek(0)
                digest = hashlib.file_digest(stream, "sha256")
            member["sha256"] = digest.hexdigest()
            encoded = json.dumps(manifest, separators=(",", ":")).encode()
            path.write_bytes(encoded)
            result = subprocess.run(
                [
                    cli,
                    "lookup-psp-elf-fetch",
                    bundle,
                    "--manifest-sha256",
                    hashlib.sha256(encoded).hexdigest(),
                    "--image",
                    image,
                    "--address",
                    hex(address),
                ],
                capture_output=True,
                text=True,
            )
            assert result.returncode and expected in result.stderr, (
                name,
                result.stderr,
            )
    return list(cases)
