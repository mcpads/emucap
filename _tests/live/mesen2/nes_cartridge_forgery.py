"""Challenge the native row seal, physical mapper geometry and original media bytes."""
import hashlib
import json
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path


def check(cli, source, rom, *, sms=False):
    system = "SMS" if sms else "NES"
    profile = "sms" if sms else "nes"
    cases = {
        "same_byte_other_bank": f"{system} native opcode row digest differs",
        "wrong_low_address": "SMS M1 cartridge offset contradicts" if sms else "NES physical fetch offset contradicts",
        "prg_as_ram": f"invalid {system} non-PRG source",
        "wrong_opcode": f"{system} serviced opcode differs",
    }
    results = {}
    for mode, reason in cases.items():
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / source.name
            shutil.copytree(source, dest)
            manifest = dest / "manifest.json"
            m = json.loads(manifest.read_bytes())
            member = next(e for e in m["members"] if e["role"] == "events")
            events = dest / member["path"]
            lines = events.read_bytes().splitlines(keepends=True)
            changed = False
            seal = hashlib.sha256()
            for i, line in enumerate(lines):
                event = json.loads(line)
                payload = event["payload"]
                rewrite = False
                if event["class"] == profile + "_cartridge_fetch_block":
                    raw = bytearray.fromhex(payload["data"])
                    for off in range(0, len(raw), 32):
                        if changed or struct.unpack_from("<IH", raw, off+24) != ((0xa000, 0xa000) if sms else (0, 0x8000)):
                            continue
                        assert raw[off+30:off+32] == bytes((0x3e if sms else 0xa9, 1))
                        if mode == "same_byte_other_bank":
                            struct.pack_into("<I", raw, off+24, 0xe000 if sms else 0x4000)
                        elif mode == "wrong_low_address":
                            raw[off+24] = 1
                        elif mode == "prg_as_ram":
                            raw[off+31] = 2 if sms else 0
                        else:
                            raw[off+30] ^= 1
                        changed = rewrite = True
                    seal.update(raw)
                    payload["data"] = raw.hex()
                elif event["class"] == profile + "_cartridge_fetch_fence" and payload["closing"]:
                    if mode != "same_byte_other_bank":
                        payload["rows_sha256"] = seal.hexdigest()
                        rewrite = True
                if rewrite:
                    lines[i] = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    assert len(lines[i]) == len(line)
            assert changed
            events.write_bytes(b"".join(lines))
            member["sha256"] = hashlib.sha256(events.read_bytes()).hexdigest()
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            r = subprocess.run([cli, f"lookup-{profile}-cartridge-fetch", dest, "--manifest-sha256",
                                hashlib.sha256(manifest.read_bytes()).hexdigest(), "--address",
                                "0x8000", "--rom", rom], capture_output=True, text=True)
            assert r.returncode and reason in r.stderr, (mode, r.stderr)
            results[mode] = r.stderr.strip()
    return results
