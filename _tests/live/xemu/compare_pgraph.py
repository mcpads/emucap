#!/usr/bin/env python3
"""Compare bracketed PGRAPH notifications and the sealed Xbox CPU records from two runs."""

import argparse
import json
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from instruction_block import decoded_rows
from observation_speed import ROOT


def rows(bundle):
    for chunk in sorted((bundle / "events").glob("*.ndjson")):
        with chunk.open() as f:
            for line in f:
                event = json.loads(line)
                if event["class"] == "xbox_x86_instruction_block":
                    yield from decoded_rows(event, 145)


def observation(directory, name, capture):
    bracket = json.loads((directory / f"{name}-devices.json").read_text())
    assert bracket["manifest_sha256"] == capture["bundle"]["manifest_sha256"]
    assert bracket["epoch"] == capture["coverage"]["clock_epoch"]
    events = {e["sequence"]: e for e in bracket["events"]}
    assert list(events) == list(range(bracket["before"], bracket["after"]))
    groups = []
    for pci in events.values():
        if pci["stage"] != "pgraph_pci_irq_update":
            continue
        phases = [pci]
        for stage in [
            "pgraph_pending",
            "nv097_method",
            "fifo_pull_attempt",
            "dma_put_kick",
        ]:
            p = events.get(phases[-1]["parent_sequence"])
            if p is None:
                break
            assert p["stage"] == stage
            phases.append(p)
        groups.append(list(reversed(phases)))
    deliveries = [
        e
        for e in events.values()
        if e["stage"] == "cpu_hardware_interrupt" and e["detail"]["vector"] == 0x33
    ]
    return dict(
        epoch=bracket["epoch"],
        before=bracket["before"],
        after=bracket["after"],
        manifest_sha256=bracket["manifest_sha256"],
        notifications=groups,
        vector_33=deliveries,
        cpu_rows={},
    )


def verify(cli, capture):
    ref = capture["bundle"]
    verdict = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )
    assert verdict["producer_coverage"] == capture["coverage"]
    assert verdict["producer_coverage"]["status"] == "native_ordinals"
    assert verdict["instruction_records"] == capture["rows"]
    assert verdict["chunks"][-1]["chain_sha256"] == capture["chunk_chain"]


def main(directory, cli):
    r = json.loads((directory / "result.json").read_text())
    names = ["first", "restored"]
    for name in names:
        verify(cli, r[name])
    runs = [observation(directory, name, r[name]) for name in names]
    streams = [rows(Path(r[n]["bundle"]["bundle_path"])) for n in names]
    targets = []
    for run in runs:
        targets.append(
            {v["detail"]["next_dispatch_ordinal"]: v for v in run["vector_33"]}
        )
    difference = None
    checked = 0
    for a, b in zip(*streams, strict=True):
        oa, ta, ra = a
        ob, tb, rb = b
        assert oa == ob
        checked += 1
        if difference is None and (ta != tb or ra != rb):
            aa, bb = struct.unpack("<145I", ra), struct.unpack("<145I", rb)
            difference = dict(
                ordinal=oa,
                ticks=[ta, tb],
                pcs=[aa[0], bb[0]],
                cells=[[i, x, y] for i, (x, y) in enumerate(zip(aa, bb)) if x != y],
            )
        for (ordinal, tick, raw), target, run in zip((a, b), targets, runs):
            if ordinal not in target:
                continue
            s = struct.unpack("<145I", raw)
            detail = target[ordinal]["detail"]
            assert (s[139], s[141]) == (detail["interrupt_count"], detail["vector"])
            run["cpu_rows"][ordinal] = dict(
                pc=s[0],
                tick=tick,
                opcode=raw[28 : 28 + s[6]].hex(),
                interrupt_count=s[139],
            )
    assert checked == r["first"]["rows"] == r["restored"]["rows"]
    return dict(
        checked_cpu_rows=checked,
        first_difference=difference,
        chunk_chain_equal=r["first"]["chunk_chain"] == r["restored"]["chunk_chain"],
        runs=dict(zip(names, runs)),
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("directory", type=Path)
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = p.parse_args()
    print(json.dumps(main(args.directory, args.cli), indent=2))
