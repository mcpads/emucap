"""Independent tiny-fixture comparison of EIB1 register cells and the original N64 row class."""

import json
import shutil
import struct
import subprocess
import hashlib
from pathlib import Path

BLOCK = "n64_r4300_instruction_block"
RAW = "n64_r4300_instruction"


def decoded(campaign):
    result = []
    for window in campaign["windows"]:
        for path in sorted((Path(window["bundle_path"]) / "events").glob("*.ndjson")):
            for line in path.read_bytes().splitlines():
                event = json.loads(line)
                p = event["payload"]
                if event["class"] == RAW:
                    state = struct.pack(
                        "<4I34Q32I32Q3I",
                        p["pc"],
                        p["physical_address"],
                        p["opcode"],
                        p["delay_slot"],
                        *(p[f"r{i}"] for i in range(32)),
                        p["hi"],
                        p["lo"],
                        *(p[f"cp0_{i}"] for i in range(32)),
                        *(p[f"f{i}"] for i in range(32)),
                        p["fcr0"],
                        p["fcr31"],
                        p["llbit"],
                    )
                    result.append((p["ordinal"], event["clock"]["tick"], state))
                elif event["class"] == BLOCK:
                    b = bytes.fromhex(p["block_hex"])
                    magic, width, rows, ordinal, tick = struct.unpack_from("<4sHHQQ", b)
                    assert (
                        magic == b"EIB1"
                        and width == 171
                        and rows == p["rows"]
                        and ordinal == p["ordinal"]
                    )
                    cells = list(struct.unpack_from("<171I", b, 24))
                    tail = iter(b[708:])

                    def var():
                        value = 0
                        for shift in range(0, 70, 7):
                            byte = next(tail)
                            value |= (byte & 127) << shift
                            if byte < 128:
                                return value
                        raise AssertionError("overlong EIB1 integer")

                    for i in range(rows):
                        if i:
                            tick += var()
                            j = 0
                            for _ in range(var()):
                                j += var()
                                cells[j] ^= var()
                                j += 1
                        result.append((ordinal + i, tick, struct.pack("<171I", *cells)))
                    assert next(tail, None) is None
    return result


def reject_modified_first_block(cli, base, window):
    target = base / "changed-entry" / Path(window["bundle_path"]).name
    shutil.copytree(window["bundle_path"], target)
    manifest = target / "manifest.json"
    m = json.loads(manifest.read_bytes())
    chunk = next(x for x in m["members"] if x["role"] == "events")
    path = target / chunk["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        e = json.loads(line)
        if e["class"] == BLOCK:
            b = bytearray.fromhex(e["payload"]["block_hex"])
            b[32] ^= 1  # opcode in the first full register row
            e["payload"]["block_hex"] = b.hex()
            lines[i] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
            break
    else:
        raise AssertionError("missing launch block")
    data = b"".join(lines)
    path.write_bytes(data)
    chunk.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    raw = json.dumps(m, separators=(",", ":")).encode()
    manifest.write_bytes(raw)
    verify = subprocess.run(
        [
            cli,
            "verify-instruction-trace",
            target,
            "--manifest-sha256",
            hashlib.sha256(raw).hexdigest(),
        ],
        capture_output=True,
    )
    assert verify.returncode and b"R4300 first EIB1 row" in verify.stderr, verify.stderr
