#!/usr/bin/env python3
"""Compare direct DualShock2 SIO2 publications with the bytes read into EE RAM."""

import argparse
from importlib import import_module
import json
from pathlib import Path
import subprocess

from pcsx2_sio2_guest import fixture, RESULTS

ee = import_module("pcsx2-ee-marked")
READ = "ps2_sio2_pad_response"
FENCE = "ps2_sio2_pad_fence"


def memory(w, addr, n):
    return bytes.fromhex(
        w.call("read_memory", {"memory_type": "ee", "address": addr, "length": n})[
            "hex"
        ]
    )


def count(w):
    return int.from_bytes(memory(w, RESULTS, 4), "little")


def capture(w, out, frames, decl=None, plan=None):
    args = dict(
        origin="external_save_alignment" if decl else "next_frame_boundary",
        frames=frames,
        event_classes=[
            "frame_boundary",
            ee.BLOCK,
            ee.SAVED if decl else ee.FENCE,
            READ,
            FENCE,
            "frame_completed",
        ],
        output_root=str(out),
        limits={"max_host_ms": 120000},
    )
    if decl:
        args["save_start"] = decl
    if plan is not None:
        args["poll_replay"] = dict(
            format="pcsx2_sio2_pad0_replay_v1",
            entries=[dict(selector=0, controller_word=x) for x in plan],
        )
    return ee.debug(w, "record_window", args)


def live(a):
    root = a.output.resolve()
    root.mkdir(exist_ok=False, parents=True)
    game = a.content or root / "sio2.elf"
    if not a.content:
        fixture(game)
    cli = a.bin / "emucap"

    def cmd(*args):
        return json.loads(subprocess.check_output([cli, *args]))

    pending, final = root / "pending.p2s", root / "final.p2s"
    with ee.launch(a, root / "source", game) as w:
        start = w.call("status")["recording"]["frame"]
        while start < a.field:
            w.call("step", {"unit": "frames", "count": min(60, a.field - start)})
            start = w.call("status")["recording"]["frame"]
        if not a.content:
            base = count(w)
            assert base > 0
        w.call("save_state", {"path": str(pending), "mark_external_origin": True})
        ref = capture(w, root, 2)
        assert ref["integrity"] == "complete", ref
        cmd(
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())
        by_frame = [[], []]
        for f in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
            for row in map(json.loads, f.open()):
                if row["class"] == READ:
                    by_frame[row["frame"] - manifest["scope"]["f_start"]].append(
                        row["payload"]
                    )
        ns = list(map(len, by_frame))
        if not a.content:
            assert all(ns) and count(w) == base + sum(ns)
        assert sum(ns) <= 1024
    with ee.launch(a, root / "calibrate", game) as w:
        ee.calibrate(w, pending, final)
    decl = cmd("inspect-ps2-save", final)
    words = [0xFFFF ^ (1 << (i % 16)) for i in range(sum(ns))]
    indices = []
    verifications = []
    for name, parts in [("split", [1, 1]), ("whole", [2])]:
        out = root / name
        refs = []
        mans = []
        pos = 0
        field = 0
        with ee.launch(a, out, game) as w:
            for i, n in enumerate(parts):
                length = sum(ns[field : field + n])
                ref = capture(
                    w, out, n, decl if i == 0 else None, words[pos : pos + length]
                )
                assert ref["integrity"] == "complete", ref
                verified = cmd(
                    "verify-controller-polls",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                )
                assert verified["polls"] == length == verified["replayed"], verified
                if not a.content:
                    assert count(w) == base + pos + length
                    for j in range(pos, pos + length):
                        sample = memory(w, RESULTS + 0x100 + 8 * ((base + j) % 256), 5)
                        assert (
                            sample[:3] == b"\xff\x41\x5a"
                            and int.from_bytes(sample[3:], "big") == words[j]
                        ), (j, sample, words[j])
                refs.append(ref)
                mans.append(
                    json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())
                )
                verifications.append(verified)
                pos += length
                field += n
            indices.append(ee.index(out, refs, mans))
            if name == "split" and ns[0]:
                failed = capture(w, out, 1, decl, words[: ns[0] - 1])
                assert (
                    failed["integrity"] != "complete"
                    and failed["cleanup"]["hooks"] == "released"
                ), failed
            if name == "whole" and not a.content:
                old = w.call("debug", {"operation": "describe"})["capability_revision"]
                ee.debug(w, "set_input", {"port": 0, "buttons": ["cross"]})
                held = w.call("status")
                assert READ not in {
                    c["id"] for c in held["recording_capability"]["event_classes"]
                }
                frame = held["recording"]["frame"]
                reject = root / "stale"
                reject.mkdir()
                refused = w.call(
                    "debug",
                    {
                        "operation": "record_window",
                        "known_capability_revision": old,
                        "arguments": {
                            "origin": "next_frame_boundary",
                            "frames": 1,
                            "event_classes": [
                                "frame_boundary",
                                ee.BLOCK,
                                ee.FENCE,
                                "frame_completed",
                            ],
                            "output_root": str(reject),
                        },
                    },
                    error=True,
                )
                assert "debug capability revision changed" in str(refused).lower() and not list(reject.iterdir())
                assert w.call("status")["recording"]["frame"] == frame
                ee.debug(w, "set_input", {"port": 0, "buttons": []})
                assert READ in {
                    c["id"]
                    for c in w.call("status")["recording_capability"]["event_classes"]
                }
    compared = cmd("compare-instruction-campaigns", *indices)
    (root / "result.json").write_text(
        json.dumps(
            dict(
                counts=ns,
                original_guest_reads=base if not a.content else None,
                verifications=verifications,
                comparison=compared,
            ),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for n in ["repo", "bin", "bios", "output"]:
        p.add_argument("--" + n, type=Path, required=True)
    p.add_argument("--native", type=Path)
    p.add_argument("--content", type=Path)
    p.add_argument("--field", type=int, default=240)
    live(p.parse_args())
