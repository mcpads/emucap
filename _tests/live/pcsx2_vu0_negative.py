"""Reseal transport metadata to exercise VU0 semantic rejection independently."""

import hashlib
import json
import shutil
import subprocess
import tempfile
from pathlib import Path


def reject(cli, source, field, cpu="vu0"):
    with tempfile.TemporaryDirectory() as temp:
        bundle = Path(temp) / Path(source["bundle_path"]).name
        shutil.copytree(source["bundle_path"], bundle)
        manifest = bundle / "manifest.json"
        m = json.loads(manifest.read_bytes())
        (member,) = m["members"]
        path = bundle / member["path"]
        rows = list(map(json.loads, path.read_bytes().splitlines()))
        if field == "clock":
            close = next(
                r
                for r in rows
                if r["class"] == f"ps2_{cpu}_micro_fence" and r["payload"]["closing"]
            )
            close["clock"]["tick"] += 1
            reason = f"{cpu.upper()} closing work clock differs"
        else:
            first = next(r for r in rows if r["class"] == f"ps2_{cpu}_micro_block")
            block = bytearray.fromhex(first["payload"]["block_hex"])
            if field == "future_upload":
                block[24 + 195 * 4 : 24 + 197 * 4] = b"\xff" * 8
            else:
                block[24 + 3 * 4] = 3
            first["payload"]["block_hex"] = block.hex()
            reason = (
                "invalid VU1 invocation"
                if field == "future_upload"
                else "invalid VU0 pair decode"
            )
        encoded = b"".join(
            json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
        )
        path.write_bytes(encoded)
        member.update(bytes=len(encoded), sha256=hashlib.sha256(encoded).hexdigest())
        m["counters"]["bytes"] = len(encoded)
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        digest = hashlib.sha256(manifest.read_bytes()).hexdigest()
        result = subprocess.run(
            [cli, "verify-instruction-trace", bundle, "--manifest-sha256", digest],
            capture_output=True,
            text=True,
        )
        assert result.returncode and reason in result.stderr, result.stderr
        return result.stderr.strip()
