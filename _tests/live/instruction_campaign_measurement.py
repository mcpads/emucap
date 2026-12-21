#!/usr/bin/env python3
"""Measure across a campaign seam and compare both endpoints to their on-disk rows."""
import argparse
import json
import subprocess
import tempfile
from pathlib import Path

from instruction_measurement import check, JOINT


def run(cli, index, cpu):
    def invoke(command, *args):
        return json.loads(subprocess.check_output([cli, command, *args]))
    chain = invoke("verify-instruction-campaign", index)["chain_sha256"]
    header, *windows = [json.loads(line) for line in index.read_text().splitlines()]
    base = 0
    previous = None
    for ref in windows:
        path = index.parent / ref["bundle_path"]
        digest = ref["manifest_sha256"]
        trace = invoke("verify-instruction-trace", path, "--manifest-sha256", digest)
        cls = trace["event_class"]
        count = trace["instruction_records"]
        if cls in JOINT:
            key = {"nds_scheduler_instruction":"scheduler", "md_scheduler_instruction":"md_scheduler",
                   "neogeo_scheduler_instruction":"neo_scheduler"}[cls]
            lane = "m68k" if cpu == "m68000" else cpu
            span = trace[key]
            count = span["end"][lane]["ordinal"] - span["start"][lane]["ordinal"]
        if not count:
            continue
        if previous:
            break
        previous = path, digest, count
        base += count
    else:
        raise AssertionError("need two nonempty windows on the selected CPU")
    old_path, old_digest, old_count = previous
    start = check(cli, old_path / "manifest.json", old_count-1, old_count-1, cpu)["end"]
    end = check(cli, path / "manifest.json", 0, 0, cpu)["start"]
    args = ["--chain-sha256", chain, "--start", str(base-1), "--end", str(base)]
    if cpu:
        args += ["--cpu", cpu]
    result = invoke("measure-instruction-campaign", index, *args)
    start["index"], end["index"] = base-1, base
    assert result["start"] == start and result["end"] == end
    assert result["start_manifest_sha256"] == old_digest and result["end_manifest_sha256"] == digest
    assert result["dispatch_delta"] == end["native_ordinal"]-start["native_ordinal"] == 1
    assert result["tick_delta"] == end["clock_tick"]-start["clock_tick"]
    if cls == "snes_cpu_dispatch":
        assert result["cpu_cycle_delta"] == end["state"]["cpu_cycle"] - start["state"]["cpu_cycle"]

    for ref in windows:
        ref["bundle_path"] = str((index.parent / ref["bundle_path"]).resolve())
    with tempfile.TemporaryDirectory() as directory:
        def rejected(rows, params):
            f = Path(directory) / "index.jsonl"
            f.write_text("".join(json.dumps(row)+"\n" for row in [header, *rows]))
            failure = subprocess.run([cli, "measure-instruction-campaign", f, *params], capture_output=True, text=True)
            assert failure.returncode and not failure.stdout, failure
            return failure.stderr.strip()
        result["rejected"] = {
            "reordered": rejected(list(reversed(windows)), args),
            "truncated": rejected(windows[:-1], args),
            "wrong_chain": rejected(windows, [args[0], "0"*64, *args[2:]]),
        }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("index", type=Path)
    parser.add_argument("--cpu")
    args = parser.parse_args()
    print(json.dumps(run(args.cli, args.index, args.cpu), indent=2))
