#!/usr/bin/env python3
"""Cross-check interval and campaign endpoint projections against a native 0046 split/whole witness."""
import argparse
import hashlib
import json
import shutil
import struct
import subprocess
from pathlib import Path

ROW = struct.Struct("<QQQQI5H6B")


def load(p):
    return json.loads(p.read_bytes())


def call(cli, *args, reject=None):
    run = subprocess.run([cli, *map(str, args)], capture_output=True, text=True)
    if reject:
        assert run.returncode and reject in run.stderr, run.stderr
        return
    assert not run.returncode, run.stderr
    return json.loads(run.stdout)


def rows(ref):
    bundle = Path(ref["path"])
    batches = []
    for path in sorted((bundle / "events").glob("*.ndjson")):
        for line in path.read_bytes().splitlines():
            e = json.loads(line)
            if e["class"] == "snes_joint_bus_block":
                for r in ROW.iter_unpack(bytes.fromhex(e["payload"]["data"])):
                    batches.append((r, e["sequence"], e["frame"]))
    return batches


def write_index(out, refs):
    ms = [load(Path(r["path"]) / "manifest.json")["scope"] for r in refs]
    entries = [
        dict(origin=ms[0]["origin"], f_start=ms[0]["f_start"], f_end=ms[-1]["f_end"])
    ]
    entries.extend(
        dict(bundle_path=r["path"], manifest_sha256=r["manifest_sha256"]) for r in refs
    )
    out.write_text("".join(json.dumps(e) + "\n" for e in entries))


def shift_port_counter(ref, out):
    """Produce an internally valid window whose native port frontier skips one prior access."""
    src = Path(ref["path"])
    dest = out / src.name
    shutil.copytree(src, dest)
    m = load(dest / "manifest.json")
    member = next(e for e in m["members"] if e["role"] == "events")
    path = dest / member["path"]
    events = [json.loads(line) for line in path.read_bytes().splitlines()]
    native = hashlib.sha256()
    for e in events:
        p = e["payload"]
        if e["class"] == "snes_joint_bus_fence":
            e["clock"]["tick"] += 1
            p["ports"] += 1
            if p["closing"]:
                p["rows_sha256"] = native.hexdigest()
                native = hashlib.sha256()
        elif e["class"] == "snes_joint_bus_block":
            e["clock"]["tick"] += 1
            p["ordinal"] += 1
            changed = bytearray()
            for row in ROW.iter_unpack(bytes.fromhex(p["data"])):
                changed.extend(
                    ROW.pack(row[0] + 1, row[1] + int(row[10] >= 2), *row[2:])
                )
            p["data"] = changed.hex()
            native.update(changed)
    raw = b"".join(
        json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
    )
    path.write_bytes(raw)
    member["sha256"] = hashlib.sha256(raw).hexdigest()
    member["bytes"] = m["counters"]["bytes"] = len(raw)
    raw = json.dumps(m, separators=(",", ":")).encode()
    (dest / "manifest.json").write_bytes(raw)
    return dict(path=str(dest), manifest_sha256=hashlib.sha256(raw).hexdigest())


def verify(root, out, cli):
    split = load(root / "split/captures.json")
    whole = load(root / "whole/captures.json")[0]
    index = out / (root.name + ".jsonl")
    write_index(index, split)
    campaign = call(cli, "verify-instruction-campaign", index)
    whole_rows = rows(whole)
    split_frames = list(map(rows, split))
    counts = [sum(r[0][10] == k for r in whole_rows) for k in range(6)]
    assert campaign["instruction_records"] == sum(counts[:2])
    iargs = [
        "measure-instruction-interval",
        whole["path"],
        "--manifest-sha256",
        whole["manifest_sha256"],
    ]
    cargs = [
        "measure-instruction-campaign",
        index,
        "--chain-sha256",
        campaign["chain_sha256"],
    ]
    for prefix in (iargs, cargs):
        call(cli, *prefix, "--start", 0, "--end", 0, reject="requires --cpu")
        call(
            cli,
            *prefix,
            "--start",
            0,
            "--end",
            0,
            "--cpu",
            "z80",
            reject="requires --cpu"
        )
    shifted = shift_port_counter(split[-1], out / (root.name + "-shifted"))
    call(
        cli,
        "verify-snes-joint-bus",
        shifted["path"],
        "--manifest-sha256",
        shifted["manifest_sha256"],
    )
    broken_index = out / (root.name + "-seam.jsonl")
    write_index(broken_index, [split[0], shifted])
    call(
        cli,
        "measure-instruction-campaign",
        broken_index,
        "--chain-sha256",
        campaign["chain_sha256"],
        "--cpu",
        "spc700",
        "--start",
        0,
        "--end",
        0,
        reject="seam mismatch",
    )
    result = {}
    for k, cpu in enumerate(["65816", "spc700"]):
        ordered = [r for r in whole_rows if r[0][10] == k]
        per_frame = [[r for r in f if r[0][10] == k] for f in split_frames]
        combined = per_frame[0] + per_frame[1]
        seam = len(per_frame[0])
        cases = {"seam": (seam - 1, seam), "zero": (0, 0), "all": (0, len(ordered) - 1)}
        # An SPC catch-up batch may execute several opcodes at one SNES master tick.
        if k == 1:
            n = next(
                n
                for n in range(len(ordered) - 1)
                if ordered[n][0][2] == ordered[n + 1][0][2]
            )
            cases["same_master"] = (n, n + 1)
        n = next(
            (
                n
                for n in range(len(ordered) - 1)
                if any(
                    entry[0][10] >= 2
                    for entry in whole_rows[
                        ordered[n][0][0]
                        - whole_rows[0][0][0]
                        + 1 : ordered[n + 1][0][0]
                        - whole_rows[0][0][0]
                    ]
                )
            ),
            None,
        )
        if n is not None:
            cases["mailbox_gap"] = (n, n + 1)
        metrics = {}
        for label, (a, b) in cases.items():
            for src, prefix in [(ordered, iargs), (combined, cargs)]:
                m = call(cli, *prefix, "--cpu", cpu, "--start", a, "--end", b)
                assert m["dispatch_delta"] == b - a and m["clock_domain"] == (
                    "snes_master" if k == 0 else "snes.spc700_cycle"
                )
                for name, idx in [("start", a), ("end", b)]:
                    (r, seq, frame), point = src[idx], m[name]
                    assert (
                        point["index"],
                        point["native_ordinal"],
                        point["pc"],
                        point["clock_tick"],
                        point["event_sequence"],
                        point["frame"],
                    ) == (idx, r[1], r[4], r[2 + k], seq, frame)
                    state = point["state"]
                    assert (
                        state["opcode"],
                        state["bus_ordinal"],
                        state["master_clock"],
                        state["a"],
                        state["x"],
                        state["y"],
                        state["sp"],
                    ) == (r[11], r[0], r[2], *r[5:9])
                    if k == 0:
                        assert (
                            state["k"],
                            state["d"],
                            state["dbr"],
                            state["ps"],
                            state["emulation"],
                        ) == (r[4] >> 16, r[9], r[12], r[13], bool(r[14]))
                    else:
                        assert state["psw"] == r[13]
                ticks = src[b][0][2 + k] - src[a][0][2 + k]
                assert ticks == m["tick_delta"] and m.get("cpu_cycle_delta") == (
                    src[b][0][3] - src[a][0][3] if k == 0 else None
                )
                if label in metrics:
                    assert ticks == metrics[label]
                metrics[label] = ticks
        call(
            cli,
            *iargs,
            "--cpu",
            cpu,
            "--start",
            0,
            "--end",
            len(ordered),
            reject="exceeds"
        )
        call(
            cli,
            *cargs,
            "--cpu",
            cpu,
            "--start",
            0,
            "--end",
            len(ordered),
            reject="outside"
        )
        result[cpu] = metrics
    call(
        cli,
        *cargs[:3],
        "0" * 64,
        "--cpu",
        "65816",
        "--start",
        0,
        "--end",
        1,
        reject="chain digest mismatch"
    )
    for invalid in sorted(root.glob("invalid-*/capture-*")):
        call(
            cli,
            "measure-instruction-interval",
            invalid,
            "--manifest-sha256",
            hashlib.sha256((invalid / "manifest.json").read_bytes()).hexdigest(),
            "--cpu",
            "spc700",
            "--start",
            0,
            "--end",
            0,
            reject="SNES joint",
        )
    return dict(rows=counts, chain_sha256=campaign["chain_sha256"], ticks=result)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("witness", type=Path, nargs="+")
    a = p.parse_args()
    a.output.mkdir(parents=True, exist_ok=False)
    result = {r.name: verify(r, a.output, a.cli) for r in a.witness}
    (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
