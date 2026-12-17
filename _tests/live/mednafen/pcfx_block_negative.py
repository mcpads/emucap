"""Re-seal deliberately changed event members and their physical accounting."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess

BLOCK = "pcfx_v810_instruction_block"
FENCE = "pcfx_instruction_fence"


def resealed(cli, source, out, kind, independent):
    dest = out / kind / Path(source["bundle_path"]).name
    shutil.copytree(source["bundle_path"], dest)
    try:
        mf = dest / "manifest.json"
        m = json.loads(mf.read_bytes())
        (member,) = m["members"]
        path = dest / member["path"]
        rows = list(map(json.loads, path.read_bytes().splitlines()))
        first = next(i for i, r in enumerate(rows) if r["class"] == BLOCK)
        if kind == "empty-reset":
            rows = [r for r in rows if r["class"] != BLOCK]
            next(r for r in rows if r["class"] == FENCE and r["payload"]["closing"])[
                "payload"
            ]["ordinal"] = 0
        elif kind == "drop-middle":
            del rows[first + 1]
        else:
            e = rows[first]
            data = bytearray.fromhex(e["payload"]["block_hex"])
            if kind == "header-tick":
                data[16] ^= 1
            elif kind == "odd-pc":
                data[24] ^= 1
            elif kind == "zero-register":
                data[24 + 3 * 4] ^= 1
            elif kind == "changed-r31":
                data[24 + (3 + 31) * 4] ^= 1
            else:
                raise ValueError(kind)
            e["payload"]["block_hex"] = data.hex()
        for i, row in enumerate(rows):
            row["sequence"] = i
        encoded = b"".join(
            json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
        )
        path.write_bytes(encoded)
        member.update(
            records=len(rows),
            bytes=len(encoded),
            sha256=hashlib.sha256(encoded).hexdigest(),
        )
        m["counters"].update(events=len(rows), bytes=len(encoded))
        mbytes = json.dumps(m, separators=(",", ":")).encode()
        mf.write_bytes(mbytes)
        forged = dict(
            bundle_path=str(dest), manifest_sha256=hashlib.sha256(mbytes).hexdigest()
        )
        if kind == "changed-r31":
            indexes = []
            for n, ref in enumerate((independent, forged)):
                index = out / kind / f"index{n}.jsonl"
                scope = dict(origin="reset_release", f_start=0, f_end=1)
                index.write_text(
                    json.dumps(scope)
                    + "\n"
                    + json.dumps({k: ref[k] for k in forged})
                    + "\n"
                )
                indexes.append(index)
            cmd = [cli, "compare-instruction-campaigns", *indexes]
        else:
            cmd = [
                cli,
                "verify-instruction-trace",
                dest,
                "--manifest-sha256",
                forged["manifest_sha256"],
            ]
        r = subprocess.run(cmd, capture_output=True, text=True)
        expected = {
            "empty-reset": "empty V810 reset interval",
            "drop-middle": "native opcode ordinal mismatch",
            "header-tick": "instruction block header and envelope disagree",
            "odd-pc": "invalid V810 fetch",
            "zero-register": "invalid V810 fetch",
            "changed-r31": "guest dispatch stream differs",
        }
        assert r.returncode and expected[kind] in r.stderr, (kind, r.stderr)
        return r.stderr.strip()
    finally:
        shutil.rmtree(dest.parent)
