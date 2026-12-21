"""Keep event counts, byte lengths and both hashes valid while editing one physical WRAM row."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def check(cli, source, address, *, hdma=False):
    errors = {}
    cases = (
        ("owner", "writer differs from actual preceding"),
        ("mirror", "invalid committed SNES WRAM bus address"),
        ("value", "opcode differs from the most recent"),
    )
    if hdma:
        cases = (
            ("dma_tag", "SNES WRAM native row digest differs"),
            ("cpu_tag", "writer differs from actual preceding"),
        )
    for kind, reason in cases:
        with tempfile.TemporaryDirectory(prefix="snes-wram-reseal-") as d:
            bundle = Path(d) / source.name
            shutil.copytree(source, bundle)
            path = bundle / "manifest.json"
            manifest = json.loads(path.read_bytes())
            changed = False
            digest = hashlib.sha256()
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                events = bundle / member["path"]
                with events.open("r+b") as f:
                    for line in iter(f.readline, b""):
                        event = json.loads(line)
                        p = event["payload"]
                        replace = False
                        if event["class"] == "snes_wram_bus_block":
                            raw = bytearray.fromhex(p["data"])
                            for i in range(0, len(raw), 48):
                                if (
                                    not changed
                                    and raw[i + 44] == (4 if hdma else 1)
                                    and int.from_bytes(raw[i + 36 : i + 40], "little")
                                    == 0x1000
                                ):
                                    if kind == "dma_tag":
                                        raw[i + 44] = 3
                                        raw[i + 47] = 0
                                    elif kind == "cpu_tag":
                                        raw[i + 44] = 1
                                    else:
                                        idx = {"owner": 40, "mirror": 32, "value": 45}[
                                            kind
                                        ]
                                        raw[i + idx] ^= 1
                                    changed = True
                                    replace = True
                            p["data"] = raw.hex()
                            digest.update(raw)
                        elif event["class"] in (
                            "snes_wram_bus_fence",
                            "snes_wram_writer_fence",
                        ):
                            if p["closing"] and kind != "dma_tag":
                                p["rows_sha256"] = digest.hexdigest()
                                replace = True
                            else:
                                digest = hashlib.sha256()
                        if replace:
                            data = (
                                json.dumps(event, separators=(",", ":")).encode()
                                + b"\n"
                            )
                            assert len(data) == len(line)
                            f.seek(-len(line), 1)
                            f.write(data)
                with events.open("rb") as f:
                    member["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
            assert changed
            path.write_text(json.dumps(manifest, separators=(",", ":")))
            run = subprocess.run(
                [
                    cli,
                    "lookup-snes-wram-writer",
                    bundle,
                    "--manifest-sha256",
                    hashlib.sha256(path.read_bytes()).hexdigest(),
                    "--address",
                    hex(address),
                ],
                capture_output=True,
                text=True,
            )
            assert run.returncode and reason in run.stderr, (kind, run.stderr)
            errors[kind] = run.stderr.strip()
    return errors
