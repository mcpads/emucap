#!/usr/bin/env python3
"""Exercise SH-4 dispatch receipts at actual VBlank parks through the public Flycast session."""

import argparse
from collections import Counter, deque
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import threading
import sys

from instruction_clock import ENTRY, ROOT, Witness, free_port, write_elf
from dispatch_trace import WORDS, FPSCR

OP = "dreamcast_sh4_instruction"
CLASSES = ["frame_boundary", OP, OP + "_fence", "frame_completed"]


def read(path):
    return json.loads(path.read_text())


def record_campaign(cli, path, refs):
    manifests = [read(Path(x["bundle_path"]) / "manifest.json") for x in refs]
    header = {
        "origin": "next_frame_boundary",
        "f_start": manifests[0]["scope"]["f_start"],
        "f_end": manifests[-1]["scope"]["f_end"],
    }
    rows = [header] + [
        {k: x[k] for k in ("bundle_path", "manifest_sha256")} for x in refs
    ]
    path.write_text("".join(json.dumps(x) + "\n" for x in rows))
    return json.loads(
        subprocess.check_output([cli, "verify-instruction-campaign", path])
    )


def verify(cli, ref, ring):
    path = Path(ref["bundle_path"])
    proof = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )
    assert proof["producer_coverage"]["status"] == "native_ordinals", proof
    retained = deque(maxlen=len(ring))
    slots = Counter()
    selected = Counter()
    for f in sorted((path / "events").glob("*.ndjson")):
        for line in f.open():
            r = json.loads(line)
            if r["class"] != OP:
                continue
            p = r["payload"]
            slots[p["slot_kind"]] += 1
            if ENTRY <= p["pc"] < ENTRY + 28:
                selected[(p["pc"], p["opcode"], p["slot_kind"])] += 1
            retained.append(r)
    matched = 0
    for row, seen in zip(reversed(retained), reversed(ring)):
        p = row["payload"]
        assert (
            p["ordinal"] == seen["ordinal"]
            and p["epoch"] == seen["clock"]["clock_epoch"]
        )
        assert (
            p["pc"] == seen["pc"]
            and p["opcode"] == seen["opcode"]
            and p["fetch_sr"] == seen["fetch_sr"]
        )
        assert row["clock"]["tick"] == seen["clock"]["value"]
        for key, val in seen["registers"].items():
            if isinstance(val, list):
                wire = {
                    "r": "gpr_le",
                    "r_bank": "r_bank_le",
                    "fr": "fr_bits_le",
                    "xf": "xf_bits_le",
                }[key]
                assert struct.unpack(
                    "<" + "I" * len(val), bytes.fromhex(p[wire])
                ) == tuple(val)
            else:
                assert p[key] == val
        matched += 1
    assert matched == min(len(ring), sum(slots.values()))
    return {
        "dispatches": sum(slots.values()),
        "slots": slots,
        "ring_matches": matched,
        "guest_loop": [[*k, v] for k, v in selected.items()],
    }


def projection(refs):
    digest = hashlib.sha256()
    count = 0
    for ref in refs:
        for segment in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
            for line in segment.open():
                row = json.loads(line)
                if row["class"] != OP:
                    continue
                p = row["payload"]
                del p["ordinal"], p["epoch"]
                digest.update(
                    json.dumps(
                        [row["clock"], p], sort_keys=True, separators=(",", ":")
                    ).encode()
                    + b"\n"
                )
                count += 1
    return {"instructions": count, "sha256": digest.hexdigest()}


def observe_admission(capsule, record):
    # The normal Core capsule is updated only after a validated wire heartbeat.
    # Ignore any previously published capture from the same managed generation.
    previous = read(capsule)["capture_id"] if capsule.exists() else None
    stop = threading.Event()
    samples = {}

    def observe():
        while not stop.wait(0.05):
            try:
                current = read(capsule)
            except FileNotFoundError:
                continue
            progress = current.get("progress")
            if current["capture_id"] != previous and progress:
                samples[progress["sequence"]] = progress

    thread = threading.Thread(target=observe, daemon=True)
    thread.start()
    try:
        ref = record()
    finally:
        stop.set()
        thread.join()
    zero = [
        p
        for p in samples.values()
        if (p["frames"], p["events"], p["bytes"]) == (0, 0, 0)
    ]
    assert len(zero) >= 2, (
        "expected multiple zero-frame heartbeats during optical media admission"
    )
    return ref, {"first": zero[0], "last": zero[-1], "observed": len(zero)}


def run(args, sub, media, partitions):
    sub.mkdir()
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(sub / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
    )
    if args.flycast:
        env["FLYCAST_APP"] = str(args.flycast)
    w = Witness(sub, env, args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(system="dc", content_path=str(media), sound=False, display=False),
        )
        w.call("pause")
        st = w.call("status")
        assert st["contracts"]["state"] == "validated", st["contracts"]
        cap = st["recording_capability"]
        assert set(CLASSES) <= {c["id"] for c in cap["event_classes"]}
        host = st["emulator_identity"]["host_build"]
        fw = host["firmware_manifest"]
        assert (
            hashlib.sha256(
                json.dumps(fw, sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest()
            == host["firmware_manifest_sha256"]
        )
        info = w.call("get_rom_info")

        def debug(name, params):
            return w.call(
                "debug",
                dict(
                    operation=name,
                    arguments=params,
                    known_capability_revision=st["capability_revision"],
                ),
            )

        delta = args.start_frame - st["frame"]
        assert delta > 0, st["frame"]
        w.call("step", dict(unit="frames", count=delta))
        state = {"path": str(sub / "start.state")}
        if args.restore:
            w.call("save_state", state)
            w.call("step", dict(unit="frames", count=1))
        debug("set_trace", {"enabled": True})

        admissions = []
        capsule = (
            sub
            / "home/sessions"
            / str(session["port"])
            / "generations"
            / session["launch_id"]
            / "capture.json"
        )

        def rec(n, small=False):
            opts = dict(
                frames=n,
                event_classes=CLASSES,
                origin="next_frame_boundary",
                output_root=str(sub / "bundles"),
                limits=dict(max_host_ms=120000),
            )
            if small:
                opts["limits"]["max_events"] = 4
            if getattr(args, "require_admission_progress", False):
                ref, evidence = observe_admission(
                    capsule, lambda: debug("record_window", opts)
                )
                admissions.append(evidence)
                return ref
            return debug("record_window", opts)

        (sub / "bundles").mkdir()
        refs = []
        windows = []
        for n in partitions:
            ref = rec(n)
            refs.append(ref)
            ring = debug("get_trace", {"count": 32})["trace"]
            windows.append(verify(args.bin / "emucap", ref, ring))
        proof = record_campaign(args.bin / "emucap", sub / "campaign.jsonl", refs)
        restored = None
        if args.restore:
            original_projection = projection(refs)
            debug("set_trace", {"enabled": False})
            w.call("load_state", state)
            w.call("step", dict(unit="frames", count=1))
            debug("set_trace", {"enabled": True})
            repeated = rec(sum(partitions))
            snapshot = verify(
                args.bin / "emucap",
                repeated,
                debug("get_trace", {"count": 32})["trace"],
            )
            other = record_campaign(
                args.bin / "emucap", sub / "restored-campaign.jsonl", [repeated]
            )
            assert other["clock_epoch"] != proof["clock_epoch"]
            assert other["runtime"] == proof["runtime"]
            replay_projection = projection([repeated])
            assert replay_projection == original_projection, (
                original_projection,
                replay_projection,
            )
            restored = {
                "projection": replay_projection,
                "first_epoch": proof["clock_epoch"],
                "restored_epoch": other["clock_epoch"],
                "native_start_clock": [proof["start"]["tick"], other["start"]["tick"]],
                "native_end_clock": [proof["end"]["tick"], other["end"]["tick"]],
                "windows": snapshot,
                "campaign": other,
            }

        assert (
            proof["runtime"]["firmware_manifest_sha256"]
            == host["firmware_manifest_sha256"]
        )
        if args.kind == "dense":
            assert all(w["dispatches"] > 4096 and w["guest_loop"] for w in windows)
        cold_projection = projection(refs) if args.compare else None
        loss = None
        if args.loss:
            tiny = rec(1, True)
            manifest = read(Path(tiny["bundle_path"]) / "manifest.json")
            loss = manifest["loss"]
            assert (
                loss["truncated"]
                and loss["dropped"] > 0
                and manifest["cleanup"]["hooks"] == "released"
            )
            assert subprocess.run(
                [args.bin / "emucap", "verify-instruction-trace", tiny["bundle_path"]],
                capture_output=True,
            ).returncode
        return dict(
            windows=windows,
            proof=proof,
            firmware=fw,
            media=info,
            loss=loss,
            restored=restored,
            cold_projection=cold_projection,
            admission_progress=admissions,
        )
    finally:
        if session:
            w.call("stop", dict(launch_id=session["launch_id"]))
        w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--content", type=Path)
    p.add_argument("--flycast", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--kind", choices=["dense", "sparse", "real"], required=True)
    p.add_argument("--start-frame", type=int, default=9)
    p.add_argument("--compare", action="store_true")
    p.add_argument("--restore", action="store_true")
    p.add_argument(
        "--require-admission-progress",
        action="store_true",
        help="Require two zero-data Core heartbeats when rehashing a large optical image",
    )
    p.add_argument("--loss", action="store_true")
    args = p.parse_args()
    args.output = args.output.resolve()
    args.bin = args.bin.resolve()
    args.output.mkdir(parents=True)
    media = args.content or args.output / "guest.elf"
    if args.kind == "dense":
        write_elf(media, struct.pack("<14H2I", *WORDS, ENTRY + 16, FPSCR))
    elif args.kind == "sparse":
        write_elf(media, struct.pack("<3H", 0x001B, 0xAFFD, 0x0009))
    else:
        assert args.content
    with media.open("rb") as f:
        source_hash = hashlib.file_digest(f, "sha256").hexdigest()
    result = {"runs": [], "source_sha256": source_hash}
    for i, scope in enumerate(([1, 1], [2]) if args.compare else ([1],), 1):
        sub = args.output / f"launch-{i}"
        r = run(args, sub, media, scope)
        (sub / "result.json").write_text(json.dumps(r, indent=2) + "\n")
        assert r["proof"]["runtime"]["content"]["sha256"] == source_hash
        result["runs"].append(r)
    if args.compare:
        cmp = subprocess.run(
            [
                args.bin / "emucap",
                "compare-instruction-campaigns",
                args.output / "launch-1/campaign.jsonl",
                args.output / "launch-2/campaign.jsonl",
            ],
            capture_output=True,
            text=True,
        )
        result["projection_equal"] = (
            result["runs"][0]["cold_projection"] == result["runs"][1]["cold_projection"]
        )
        result["equal"] = cmp.returncode == 0
        result["comparison"] = cmp.stdout or cmp.stderr
    with media.open("rb") as f:
        assert hashlib.file_digest(f, "sha256").hexdigest() == source_hash
    (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
