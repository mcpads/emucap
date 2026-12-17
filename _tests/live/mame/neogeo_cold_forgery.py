"""Rehash valid-length changes to an observed cold Neo Geo archive."""
from hashlib import sha256, file_digest
from pathlib import Path
import json
import shutil
import subprocess
import tempfile


def verify(cli, source, packed=False):
    source = Path(source)
    cases = (
        ("neogeo_m68k_launch_fence", "ordinal", False, "late Neo Geo reset coordinate"),
        ("neogeo_m68k_launch_fence", "reset_sp", True, "Neo Geo reset vector differs"),
        ("neogeo_m68k_instruction", "a7", False, "first 68000 dispatch differs"),
        ("neogeo_m68k_instruction", "pc", False, "first 68000 dispatch differs"),
    )
    if packed:
        cases = cases[:2] + (
            ("neogeo_m68k_instruction_block","packed_pc",False,"first 68000 dispatch differs"),
            ("neogeo_m68k_instruction_block","packed_a7",False,"first 68000 dispatch differs"),
            ("neogeo_m68k_instruction_block","packed_ordinal",False,"instruction block header and envelope disagree"),
        )
    result = {}
    for event_class, field, closing, expected in cases:
        with tempfile.TemporaryDirectory(prefix="neo-cold-neg-") as temp:
            root = Path(temp) / source.name
            shutil.copytree(source,root)
            manifest_path = root / "manifest.json"
            manifest = json.loads(manifest_path.read_bytes())
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                path = root / member["path"]
                with path.open("r+b") as events:
                    for line in iter(events.readline,b""):
                        event = json.loads(line)
                        p = event["payload"]
                        if event["class"] != event_class or p.get("closing",False) != closing:
                            continue
                        if field.startswith("packed_"):
                            ix = {"packed_ordinal":8,"packed_pc":24,"packed_a7":24+18*4}[field]
                            buf = bytearray.fromhex(p["block_hex"])
                            buf[ix] ^= 2
                            p["block_hex"] = buf.hex()
                        else:
                            p[field] ^= 2
                        changed = json.dumps(event,separators=(",",":")).encode()+b"\n"
                        assert len(changed)==len(line)
                        events.seek(-len(line),1)
                        events.write(changed)
                        break
                    else:
                        continue
                with path.open("rb") as f:
                    member["sha256"] = file_digest(f,"sha256").hexdigest()
                break
            else:
                raise AssertionError(field)
            manifest_path.write_text(json.dumps(manifest,separators=(",",":")))
            digest = sha256(manifest_path.read_bytes()).hexdigest()
            check = subprocess.run([cli,"verify-instruction-trace",root,"--manifest-sha256",digest],
                                   capture_output=True,text=True)
            assert check.returncode and expected in check.stderr, (field,check.stderr)
            result[field] = check.stderr.strip()
    return result
