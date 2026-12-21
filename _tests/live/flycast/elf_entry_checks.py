"""Check the first dispatch against the actual input ELF and rehashed contradictory rows."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def proof(cli, ref, media):
    source = Path(ref["bundle_path"])
    digest = ref["manifest_sha256"]
    pc = 0x8C010000
    lookup = subprocess.check_output(
        [
            cli,
            "lookup-dc-elf-fetch",
            source,
            "--manifest-sha256",
            digest,
            "--elf",
            media,
            "--address",
            hex(pc),
        ]
    )
    found = json.loads(lookup)
    assert found["hits"] == 1 and found["initial_load"]["load_opcode"] == 0xD102
    assert found["observations"][0]["load_matches"] is True
    cases = {}
    for field, expected in [
        ("opcode", "first SH-4 dispatch differs"),
        ("slot_kind", "first SH-4 dispatch differs"),
        ("entry_opcode", "missing or changed SH-4 ELF entry"),
    ]:
        with tempfile.TemporaryDirectory(prefix="sh4-elf-entry-") as temp:
            target = Path(temp) / source.name
            shutil.copytree(source, target)
            path = target / "manifest.json"
            manifest = json.loads(path.read_bytes())
            changed = False
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                part = target / member["path"]
                with part.open("r+b") as f:
                    for line in iter(f.readline, b""):
                        event = json.loads(line)
                        p = event["payload"]
                        if field == "entry_opcode":
                            wanted = (
                                event["class"] == "dreamcast_sh4_elf_launch_fence"
                                and p["closing"]
                            )
                        else:
                            wanted = (
                                event["class"] == "dreamcast_sh4_instruction"
                                and p["ordinal"] == 0
                            )
                        if wanted:
                            p[field] ^= 1
                            encoded = (
                                json.dumps(event, separators=(",", ":")).encode()
                                + b"\n"
                            )
                            assert len(encoded) == len(line)
                            f.seek(-len(line), 1)
                            f.write(encoded)
                            changed = True
                            break
                if changed:
                    member["sha256"] = hashlib.sha256(part.read_bytes()).hexdigest()
                    break
            assert changed
            path.write_text(json.dumps(manifest, separators=(",", ":")))
            seal = hashlib.sha256(path.read_bytes()).hexdigest()
            check = subprocess.run(
                [cli, "verify-instruction-trace", target, "--manifest-sha256", seal],
                capture_output=True,
                text=True,
            )
            assert check.returncode and expected in check.stderr, check.stderr
            cases[field] = expected
    return {
        "file_offset": found["initial_load"]["bytes"][0]["offset"],
        "opcode": 0xD102,
        "resealed_rejections": cases,
    }
