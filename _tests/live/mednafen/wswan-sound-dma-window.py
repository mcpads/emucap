#!/usr/bin/env python3
"""Reconcile the SoundDMA native hash/counters against a complete managed CPU campaign."""
import argparse
import hashlib
import json
import runpy
import subprocess
import tempfile
from pathlib import Path
from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

BASE = runpy.run_path(str(Path(__file__).with_name("wswan-sound-dma.py")))
ROW = "wswan_sound_dma_transfer"
FENCE = ROW + "_fence"
CPU = "wswan_cpu_instruction"
CLASSES = [
    "frame_boundary",
    CPU,
    "wswan_instruction_fence",
    ROW,
    FENCE,
    "frame_completed",
]


def compact(x):
    return (json.dumps(x, separators=(",", ":")) + "\n").encode()


def negatives(cli, bundle):
    manifest = bundle / "manifest.json"
    m = json.loads(manifest.read_bytes())
    mem = next(x for x in m["members"] if x["role"] == "events")
    path = bundle / mem["path"]
    raw = path.read_bytes()
    original = manifest.read_bytes()
    errors = {}
    try:
        for what, phrase in [
            ("missing", "ordinal"),
            ("cpu", "association"),
            ("output", "digest"),
            ("counter", "count"),
            ("clock", "clock"),
        ]:
            rows = [json.loads(x) for x in raw.splitlines()]
            pos = next(i for i, e in enumerate(rows) if e["class"] == ROW)
            if what == "missing":
                rows.pop(pos)
                for i, e in enumerate(rows):
                    e["sequence"] = i
            elif what == "counter":
                next(
                    e["payload"]
                    for e in rows
                    if e["class"] == FENCE and e["payload"]["closing"]
                )["ordinal"] += 1
            else:
                data = bytearray.fromhex(rows[pos]["payload"]["row_le"])
                data[{"cpu": 16, "output": 55, "clock": 8}[what]] ^= 1
                rows[pos]["payload"]["row_le"] = data.hex()
            path.write_bytes(b"".join(map(compact, rows)))
            mem["records"] = m["counters"]["events"] = len(rows)
            mem["bytes"] = m["counters"]["bytes"] = path.stat().st_size
            mem["sha256"] = file_digest(path)
            manifest.write_bytes(compact(m).strip())
            proc = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    file_digest(manifest),
                ],
                capture_output=True,
                text=True,
            )
            assert proc.returncode and phrase in proc.stderr, (what, proc.stderr)
            errors[what] = proc.stderr.strip()
    finally:
        manifest.write_bytes(original)
        path.write_bytes(raw)
    return errors


def session(a, work, rom, lengths, budget=0, retail=False):
    work.mkdir()
    bdir = work / "bundles"
    bdir.mkdir()
    w = BASE["BASE"]["Witness"](
        work,
        host_environment(
            a.binary,
            EMUCAP_PORT=str(BASE["BASE"]["free_port"]()),
            EMUCAP_EMU_HOME=str(work / "home"),
            EMUCAP_REPO_ROOT=str(BASE["ROOT"]),
        ),
        a.bin / "emucap-mcp",
    )
    cli = a.bin / "emucap"
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="wswan",
                content_path=str(rom),
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        verify_launch(launch, a.binary)
        if retail:
            for frame in range(8, 193, 8):
                if frame >= 160:
                    buttons = {0: ["start"], 8: [], 32: ["a"], 40: []}.get(frame % 64)
                    if buttons is not None:
                        w.call(
                            "debug",
                            dict(
                                operation="set_input",
                                known_capability_revision=w.call("status")[
                                    "capability_revision"
                                ],
                                arguments=dict(buttons=buttons),
                            ),
                        )
                w.call("step", dict(unit="frames", count=8))
            w.call(
                "debug",
                dict(
                    operation="set_input",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(buttons=[]),
                ),
            )
        origin = "next_frame_boundary" if retail else "reset_release"
        refs = []
        spans = []
        instructions = 0
        for i, frames in enumerate(lengths):
            opts = dict(
                origin=origin if i == 0 else "next_frame_boundary",
                frames=frames,
                event_classes=CLASSES,
                output_root=str(bdir),
            )
            if budget:
                opts["limits"] = dict(max_events=budget)
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=opts,
                ),
            )
            bundle = Path(ref["bundle_path"])
            verify_bundle_host(bundle, launch)
            result = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ],
                capture_output=True,
                text=True,
            )
            if budget:
                assert (
                    ref["integrity"] != "complete"
                    and ref["dropped"] > 0
                    and result.returncode
                ), ref
                return dict(
                    dropped=ref["dropped"],
                    integrity=ref["integrity"],
                    rejection=result.stderr.strip(),
                )
            assert result.returncode == 0, result.stderr
            checked = json.loads(result.stdout)
            instructions += checked["instruction_records"]
            span = checked["wswan_sound_dma"]
            assert (
                span["end"]["native_sha256"]
                == w.call("get_state")["wswan_sound_dma"]["sha256_chain"]
            )
            spans.append([span["start"]["ordinal"], span["end"]["ordinal"]])
            refs.append({k: ref[k] for k in ("manifest_sha256", "bundle_path")})
        first = json.loads(
            (Path(refs[0]["bundle_path"]) / "manifest.json").read_text()
        )["scope"]["f_start"]
        (work / "campaign.jsonl").write_bytes(
            b"".join(
                map(
                    compact,
                    [
                        dict(
                            origin=origin,
                            f_start=first,
                            f_end=first + sum(lengths),
                        ),
                        *refs,
                    ],
                )
            )
        )
        return dict(
            spans=spans,
            instructions=instructions,
            host=launch["host_build"],
            manifests=[x["manifest_sha256"] for x in refs],
            last=refs[-1]["bundle_path"],
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=BASE["ROOT"] / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument(
        "--retail", type=Path, help="Optional unmodified retail cartridge at [192,193)"
    )
    a = p.parse_args()
    a.output.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        rom = work / "dma.ws"
        BASE["cartridge"](rom, True)
        split = session(a, work / "split", rom, [1, 1, 1])
        whole = session(a, work / "whole", rom, [3])
        assert split["spans"] == [[0, 289], [289, 801], [801, 1313]] and whole[
            "spans"
        ] == [[0, 1313]]
        comp = json.loads(
            subprocess.check_output(
                [
                    a.bin / "emucap",
                    "compare-instruction-campaigns",
                    work / "split/campaign.jsonl",
                    work / "whole/campaign.jsonl",
                ]
            )
        )
        rejection = negatives(a.bin / "emucap", Path(whole["last"]))
        loss = session(a, work / "loss", rom, [3], 64)
        BASE["cartridge"](rom, False)
        finite = session(a, work / "finite", rom, [1, 1])
        assert finite["spans"] == [[0, 10], [10, 10]], finite
        for info in (split, whole, finite):
            del info["last"]
        result = dict(
            host=split["host"],
            server_sha256=file_digest(a.bin / "emucap-mcp"),
            comparison=comp,
            split=split,
            whole=whole,
            finite=finite,
            loss=loss,
            rejections=rejection,
        )
        if a.retail:
            retail = session(a, work / "retail", a.retail, [1], retail=True)
            del retail["last"]
            result["retail"] = dict(rom_sha256=file_digest(a.retail), **retail)
        a.output.write_text(json.dumps(result, indent=2) + "\n")
        print("SoundDMA", split["spans"], "quiet", finite["spans"][-1], flush=True)
