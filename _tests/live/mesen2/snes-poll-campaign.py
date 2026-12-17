#!/usr/bin/env python3
"""Verify joint CPU/input continuity across one- and two-window SNES campaigns."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

CPU = ["frame_boundary", "snes_cpu_dispatch", "snes_instruction_counter_fence", "frame_completed"]
POLLS = ["snes_controller_poll_with_cpu", "snes_controller_poll_fence"]


def write_index(path, refs):
    rows = [{"origin": refs[0]["origin"], "f_start": refs[0]["f_start"], "f_end": refs[-1]["f_end"]}]
    rows += [{key: ref[key] for key in ("bundle_path", "manifest_sha256")} for ref in refs]
    path.write_text("".join(json.dumps(row) + "\n" for row in rows))
    return path


def shift_poll_ordinals(root, ref):
    bundle = root / "shifted" / Path(ref["bundle_path"]).name
    shutil.copytree(ref["bundle_path"], bundle)
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    events = bundle / member["path"]
    lines = []
    for line in events.read_bytes().splitlines(keepends=True):
        row = json.loads(line)
        if row["class"] in POLLS:
            key = "ordinal" if row["class"] == POLLS[0] else "native_count"
            row["payload"][key] += 1
            line = (json.dumps(row, separators=(",", ":")) + "\n").encode()
        lines.append(line)
    data = b"".join(lines)
    events.write_bytes(data)
    member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    (bundle / "manifest.json").write_bytes(raw)
    return dict(ref, bundle_path=str(bundle), manifest_sha256=hashlib.sha256(raw).hexdigest())


def cpu_rows(single_window_index):
    ref = json.loads(single_window_index.read_text().splitlines()[1])
    files = sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson"))
    return [(e["frame"], e["clock"], e["payload"]) for part in files
            for line in part.read_bytes().splitlines()
            if (e := json.loads(line))["class"] == "snes_cpu_dispatch"]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument("--reset", action="store_true", help="start the first window at native reset with a declared input plan")
    args = p.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rom = root / "poll.sfc"
    importlib.import_module("snes-poll-recording").fixture(rom)

    def launch(name, plans):
        out = root / name
        out.mkdir()
        env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / "home"),
                   EMUCAP_REPO_ROOT=os.getenv("EMUCAP_REPO_ROOT", str(ROOT)))
        w = Witness(out, env, args.mcp.resolve())
        handle = None

        def debug(op, **params):
            return w.call("debug", {"operation": op, "known_capability_revision": w.call("status")["capability_revision"],
                                    "arguments": params})

        def record(origin, classes, frames, **options):
            ref = debug("record_window", origin=origin, event_classes=classes, frames=frames, output_root=str(out), **options)
            assert ref["integrity"] == "complete", ref
            manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_bytes())
            return dict(ref, **{key: manifest["scope"][key] for key in ("origin", "f_start", "f_end")})

        try:
            w.process.initialize()
            w.call("bootstrap")
            handle = w.launch_frozen("snes", rom, execution_profile="repeatable")
            if not args.reset:
                record("reset_release", CPU, 1)
            refs = []
            for words in plans:
                entries = [dict(selector=0x4016, controller_word=x) for x in words]
                if args.reset and not refs:
                    refs.append(record("reset_release", CPU + POLLS, len(words) // 2,
                                       poll_replay={"format": "snes_port0_poll_replay_v1", "entries": entries},
                                       require_repeatable=True))
                else:
                    seq = debug("read_input_polls")
                    debug("queue_input_poll_replay", generation=seq["generation"], clock_epoch=seq["clock_epoch"],
                          after_sequence=seq["last_sequence"], entries=entries)
                    refs.append(record("next_frame_boundary", CPU + POLLS, len(words) // 2))
            if name == "split":
                tail = record("next_frame_boundary", CPU, 1)
                bad = write_index(root / "mixed.jsonl", refs + [tail])
                require_failure("controller latch coverage changed", "verify-instruction-campaign", bad)
                shifted = shift_poll_ordinals(root, refs[-1])
                good_single = write_index(root / "shifted-single.jsonl", [shifted])
                subprocess.run([args.cli, "verify-instruction-campaign", good_single], stdout=subprocess.DEVNULL, check=True)
                bad = write_index(root / "shifted-seam.jsonl", refs[:-1] + [shifted])
                require_failure("controller latch seam mismatch", "verify-instruction-campaign", bad)
            return write_index(root / (name + ".jsonl"), refs)
        finally:
            try:
                if handle:
                    w.call("stop", {"launch_id": handle["launch_id"]})
            finally:
                w.process.close()

    def require_failure(message, *params):
        proc = subprocess.run([args.cli, *params], capture_output=True, text=True)
        assert proc.returncode and message in proc.stderr, proc.stderr

    split = launch("split", [[1, 0], [0, 1]])
    merged = launch("merged", [[1, 0, 0, 1]])
    result = json.loads(subprocess.check_output([args.cli, "compare-instruction-campaigns", split, merged]))
    polls = result["first"]["controller_polls"]
    assert polls == result["second"]["controller_polls"] and polls["polls"] == polls["replayed"] == 4
    assert result["first"]["windows"] == 2 and result["second"]["windows"] == 1
    # Change a serial button that this ROM never reads. CPU execution can still match.
    changed = launch("changed", [[0x101, 0, 0, 1]])
    assert cpu_rows(merged) == cpu_rows(changed)
    require_failure("controller latch streams differ", "compare-instruction-campaigns", split, changed)
    (root / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
