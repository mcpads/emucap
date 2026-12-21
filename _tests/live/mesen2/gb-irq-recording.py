#!/usr/bin/env python3
"""Verify managed GB/GBC IRQ receipts, including empty boot intervals and lossy limits."""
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

guest = importlib.import_module("gb-irq-interval")
CLASSES = [
    "frame_boundary",
    "gb_sm83_irq_block",
    "gb_sm83_irq_fence",
    "frame_completed",
]


def forge(args, out, capture, scenario, expected, block):
    source = Path(capture["bundle_path"])
    dest = out / ("forged-" + scenario) / source.name
    shutil.copytree(source, dest)
    manifest = json.loads((dest / "manifest.json").read_bytes())
    member = next(x for x in manifest["members"] if x["role"] == "events")
    events = dest / member["path"]
    rows = [json.loads(line) for line in events.read_text().splitlines()]
    changed = False
    for e in rows:
        p = e.get("payload", {})
        if e["class"] == block and not changed:
            raw = bytearray.fromhex(p["data"])
            for offset in range(0, len(raw), 38):
                phase = raw[offset + 32]
                if scenario == "clock":
                    raw[offset + 8] ^= 1
                elif scenario == "before-if" and phase == 13:
                    raw[offset + 31] ^= 1
                elif scenario == "source" and phase == 13:
                    raw[offset + 30] = 3
                elif scenario == "after-if" and phase == 13:
                    raw[offset + 33] ^= 1
                elif scenario == "pop" and phase == 10:
                    raw[offset + 30] ^= 1
                elif scenario == "hash" and phase == 0:
                    raw[offset + 33] ^= 4
                else:
                    continue
                p["data"] = raw.hex()
                changed = True
                break
    assert changed
    data = b"".join(json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in rows)
    events.write_bytes(data)
    member["bytes"] = manifest["counters"]["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    (dest / "manifest.json").write_bytes(raw)
    result = subprocess.run(
        [
            args.bin / "emucap",
            "verify-gb-irq",
            dest,
            "--manifest-sha256",
            hashlib.sha256(raw).hexdigest(),
        ],
        capture_output=True,
        text=True,
    )
    assert result.returncode and expected in result.stderr, result.stderr


def run(args, system):
    out = args.output / system
    out.mkdir(parents=True)
    rom = out / ("probe." + system)
    classes = CLASSES
    if args.sources:
        classes = [c.replace("sm83_irq_", "sm83_irq_source_") for c in CLASSES]
    if args.rom:
        rom = args.rom.resolve()
    else:
        (
            importlib.import_module("gb-irq-sources") if args.sources else guest
        ).cartridge(args.header, rom)
    entry = 0x100 if args.rom else 0x150
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen(system, rom)
        status = w.call("status")
        assert set(classes) <= {
            x["id"] for x in status["recording_capability"]["event_classes"]
        }

        def record(origin, frames, selected=classes, error=False, **options):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=frames,
                        event_classes=selected,
                        output_root=str(out),
                        **options
                    ),
                ),
                error=error,
            )

        def verify(c, good=True):
            cmd = [
                args.bin / "emucap",
                "verify-gb-irq",
                c["bundle_path"],
                "--manifest-sha256",
                c["manifest_sha256"],
            ]
            p = subprocess.run(cmd, capture_output=True, text=True)
            assert (p.returncode == 0) == good, (c, p.stderr)
            return json.loads(p.stdout) if good else p.stderr

        record("launch_first_instruction", 1, classes[:2] + classes[3:], error=True)
        initial = verify(record("launch_first_instruction", 1))
        w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="gameboyMemory",
                start=entry,
                end=entry,
                pause_on_hit=True,
            ),
        )
        w.call("step", dict(unit="frames", count=500))
        assert any(e.get("pc") == entry for e in w.call("poll_events")["events"])
        w.call("clear_all_breakpoints")
        w.call("resume")
        span = 4 if args.sources else 2
        capture = record("next_frame_boundary", span)
        first = verify(capture)
        second = verify(record("next_frame_boundary", span))
        assert first["frames"][-1]["closing"] == second["frames"][0]["opening"]
        counts = [
            sum(f["counts"][i] for f in first["frames"] + second["frames"])
            for i in range(len(first["frames"][0]["counts"]))
        ]
        if args.sources:
            assert counts[13] > 0, counts
            if not args.rom:
                assert all(
                    sum(
                        f["device_requests"]["by_source"][k]
                        for f in first["frames"] + second["frames"]
                    )
                    for k in range(5)
                )
                assert all(counts[k] > 0 for k in (2, 4, 6, 9, 12, 13, 14, 15))
            negatives = [
                ("before-if", "pre-mutation value"),
                ("after-if", "IF mutation value"),
                ("source", "mutation kind or source"),
            ]
        else:
            assert all(counts), counts
            negatives = [
                ("pop", "RETI stack bytes disagree"),
                ("hash", "native row digest differs"),
            ]
        if not args.rom:
            for field, expected, phase in (
                ("accept_to_vector_cpu_ticks", 20, 6),
                ("reti_post_fetch_to_restored_pc_cpu_ticks", 12, 12),
            ):
                assert initial[field] is None
                samples = [r[field] for r in (first, second) if r[field] is not None]
                assert all(s["min"] == s["max"] == expected for s in samples)
                assert sum(s["pairs"] for s in samples) == counts[phase]
            for scenario, reason in negatives + [("clock", "row ordinal or clock")]:
                forge(args, out, capture, scenario, reason, classes[1])
        failed = record("next_frame_boundary", 2, limits=dict(max_events=4))
        assert failed["integrity"] == "lossy", failed
        verify(failed, False)
        return dict(
            counts=counts,
            initial=initial,
            first=first,
            second=second,
            loss=failed["integrity"],
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("bin", "output"):
        p.add_argument("--" + key, required=True, type=Path)
    p.add_argument("--binary", type=Path)
    p.add_argument("--header", type=Path)
    p.add_argument("--sources", action="store_true")
    p.add_argument(
        "--rom",
        type=Path,
        help="capture a private cartridge after its boot-ROM handoff",
    )
    p.add_argument("--system", choices=("gb", "gbc"))
    args = p.parse_args()
    args.output = args.output.resolve()
    args.bin = args.bin.resolve()
    if args.rom and (not args.sources or not args.system):
        p.error("--rom requires --sources and --system")
    if not args.rom and not args.header:
        p.error("generated cartridge requires --header")
    results = {
        s: run(args, s) for s in ([args.system] if args.system else ("gb", "gbc"))
    }
    (args.output / "results.json").write_text(json.dumps(results, indent=2))
