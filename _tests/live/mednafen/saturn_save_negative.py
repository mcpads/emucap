from copy import deepcopy
import hashlib
import json
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402


def rejected_request(w, opts, first):
    opts = deepcopy(opts)
    if first:
        opts["save_start"]["alignment"]["r"][0] ^= 1
    else:
        opts["save_start"]["sha256"] = "0" * 64
    before = w.call("get_state")
    bad, failed = w.call_result(
        "debug",
        dict(
            operation="record_window",
            arguments=opts,
            known_capability_revision=w.call("status")["capability_revision"],
        ),
    )
    expected = (
        "differs from saved bytes"
        if first
        else "invalid immediate Saturn master frame save declaration"
    )
    assert failed and expected in str(bad) and before == w.call("get_state"), bad
    return bad


def rehashed(a, bundle, out, label, *, instruction="saturn_master_instruction", fence="saturn_master_save_fence", mutate_event=None):
    dest = out / label / bundle.name
    copy_recording(bundle, dest)
    try:
        manifest = dest / "manifest.json"
        m = json.loads(manifest.read_bytes())
        changed = False
        for member in m["members"]:
            if member["role"] != "events":
                continue
            path = dest / member["path"]
            with path.open("r+b") as f:
                for line in iter(f.readline, b""):
                    ev = json.loads(line)
                    p = ev["payload"]
                    if mutate_event is not None:
                        if not mutate_event(ev):
                            continue
                    elif (
                        label == "first-register"
                        and ev["class"] == instruction
                    ):
                        p["r0"] = (
                            1
                            if not p["r0"]
                            else (
                                p["r0"] - 1 if str(p["r0"])[-1] != "0" else p["r0"] + 1
                            )
                        )
                    elif (
                        ev["class"] == fence
                        and label != "first-register"
                        and p["closing"] == (label == "closing-graph")
                    ):
                        old = p["media_graph_sha256"]
                        p["media_graph_sha256"] = ("1" if old[0] == "0" else "0") + old[
                            1:
                        ]
                    else:
                        continue
                    modified = json.dumps(ev, separators=(",", ":")).encode() + b"\n"
                    assert len(modified) == len(line)
                    f.seek(-len(line), 1)
                    f.write(modified)
                    changed = True
                    break
            if changed:
                with path.open("rb") as f:
                    member["sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
                break
        assert changed
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        r = subprocess.run(
            [
                a.bin / "emucap",
                "verify-instruction-trace",
                dest,
                "--manifest-sha256",
                hashlib.sha256(manifest.read_bytes()).hexdigest(),
            ],
            capture_output=True,
            text=True,
        )
        assert (
            r.returncode
            and "external save origin or first instruction differs" in r.stderr.lower()
        ), r.stderr
        return r.stderr.strip()
    finally:
        shutil.rmtree(dest.parent)
