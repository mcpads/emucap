#!/usr/bin/env python3
"""Compare typed ARM9/ARM7 instructions with their native mixed-state execution."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

import direct_entry
from processor_clock import cartridge


def program(cpu):
    base = [0x02000000, 0x03800000][cpu]
    # ARM9 BLX immediate enters an ARM BX LR; ARM7 BL targets a Thumb BX LR.
    code = struct.pack("<4H", 0xF000, (0xE802, 0xF802)[cpu], 0x4801, 0x4700)
    code += struct.pack("<I", (0xE12FFF1E, 0x46C04770)[cpu])
    code += struct.pack("<I", base + 16)
    if cpu == 0:
        words = [0xE16F2F10, 0xEE070F90, 0xEAFFFFFE]  # CLZ, CP15 WFI
    else:
        words = [0xE3A02004, 0xE59F4008, 0xE3A05080, 0xE5C45000, 0xEAFFFFFE, 0x04000301]
    return code + struct.pack("<" + "I" * len(words), *words)


def query(a, ref, rom, row, *, failure=None, pc=None):
    args = [
        a.cli_path,
        "lookup-nds-executable-fetch",
        ref["bundle_path"],
        "--manifest-sha256",
        ref["manifest_sha256"],
        "--rom",
        rom,
        "--address",
        hex(row["pc"] if pc is None else pc),
        "--typed-ordinal",
        str(row["ordinal"]),
    ]
    r = subprocess.run(args, capture_output=True, text=True)
    if failure is not None:
        assert r.returncode and failure in r.stderr, (failure, r.stderr)
        return
    assert r.returncode == 0, r.stderr
    out = json.loads(r.stdout)
    t = out["typed_dispatch"]
    assert (
        t["first"]["local_ordinal"] == row["local_ordinal"]
        and t["first"]["cpu_tick"] == row["cpu_tick"]
    )
    assert (
        t["cpu"] == ["arm9", "arm7"][row["cpu_id"]]
        and not out["native_last_writer_observed"]
    )
    return t


def resealed(root, ref, ordinal, mutate):
    original = Path(ref["bundle_path"])
    copy = root / original.name
    shutil.copytree(original, copy)
    manifest = copy / "manifest.json"
    m = json.loads(manifest.read_bytes())
    (member,) = [v for v in m["members"] if v["role"] == "events"]
    path = copy / member["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        e = json.loads(line)
        if e["class"] == direct_entry.OP and e["payload"]["ordinal"] == ordinal:
            mutate(e["payload"])
            lines[i] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
            break
    else:
        raise AssertionError(ordinal)
    data = b"".join(lines)
    m["counters"]["bytes"] += len(data) - member["bytes"]
    member["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    path.write_bytes(data)
    manifest.write_text(json.dumps(m, separators=(",", ":")))
    return dict(
        bundle_path=copy,
        manifest_sha256=hashlib.sha256(manifest.read_bytes()).hexdigest(),
    )


def trial(a, root, rom, generated):
    direct_entry.ROOT = a.repo
    a.binary = None
    a.cli = None
    a.content = None if generated else rom
    source = direct_entry.run(a, root / "run", rom, [1])
    (ref,) = source["refs"]
    samples = {}
    for file in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
        with file.open() as stream:
            for line in stream:
                e = json.loads(line)
                if e["class"] != direct_entry.OP:
                    continue
                p = e["payload"]
                key = (p["cpu_id"], p["pc"])
                samples.setdefault(key, p)
                if (
                    not generated
                    and any(k[0] == 0 for k in samples)
                    and any(k[0] == 1 for k in samples)
                ):
                    break
        if not generated and len({k[0] for k in samples}) == 2:
            break
    if not generated:
        rows = [
            next(r for (lane, _), r in samples.items() if lane == cpu) for cpu in [0, 1]
        ]
        entries = [query(a, ref, rom, r) for r in rows]
        for t in entries:
            assert any(
                c["raw_opcode"] == t["first"]["opcode"]
                for c in t["nominal_header_candidates"]
            )
        return dict(
            counts=source["dispatches"],
            entries=entries,
            server=source["server"],
        )
    results = []
    for cpu, base in enumerate((0x02000000, 0x03800000)):
        first = samples[cpu, base]
        suffix = samples[cpu, base + 2]
        pair = query(a, ref, rom, first)
        assert pair["profile"] == ["arm946e-s-thumb-le", "arm7tdmi-thumb-le"][cpu]
        assert (
            pair["suffix"]["local_ordinal"] == 1
            and pair["meaning"]["action"] == "linked_transfer"
        )
        assert (
            pair["meaning"]["direct_target"]["pc"] == base + 8
            and pair["meaning"]["direct_target"]["state"] == ["Arm", "Thumb"][cpu]
        )
        following = pair["next_cpu_dispatch"]
        assert following["local_ordinal"] == pair["suffix"]["local_ordinal"] + 1
        assert following["global_ordinal"] > pair["suffix"]["global_ordinal"]
        assert following["pc"] == pair["meaning"]["direct_target"]["pc"]
        assert bool(following["cpsr"] & 32) == (cpu == 1)
        assert following["r14"] == (base + 4) | 1
        (candidate,) = pair["nominal_header_candidates"]
        assert candidate["file_byte_offsets"] == list(
            range(0x400 + cpu * 0x400, 0x404 + cpu * 0x400)
        )
        core = query(a, ref, rom, samples[cpu, base + 16])
        assert core["profile"] == ["arm946e-s-arm-le", "arm7tdmi-arm-le"][cpu]
        assert (
            int.from_bytes(bytes.fromhex(core["bytes_le"]), "little")
            == core["nominal_header_candidates"][0]["raw_opcode"]
        )
        query(a, ref, rom, suffix, failure="unsupported")
        query(a, ref, rom, first, pc=base + 2, failure="different address")
        results.extend([pair, core])
    failures = []
    for row, field, value, reason in [
        (samples[1, 0x03800010], "opcode", 0xE16F2F10, "unsupported"),
        (samples[0, 0x02000010], "r15", 0x0200001C, "pipeline R15"),
        (samples[0, 0x02000002], "r14", 0x02000008, "intermediate LR"),
        (samples[1, 0x03800010], "cpsr", 0, "unsupported NDS CPSR"),
    ]:
        with tempfile.TemporaryDirectory(dir=root) as folder:
            bad = resealed(
                Path(folder), ref, row["ordinal"], lambda p: p.update({field: value})
            )
            selected = samples[0, 0x02000000] if field == "r14" else row
            query(a, bad, rom, selected, failure=reason)
            failures.append(field)
    return dict(
        counts=source["dispatches"],
        samples=results,
        resealed_rejections=failures,
        server=source["server"],
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    for k in ("repo", "bin-dir", "cli-path", "output", "stock"):
        p.add_argument("--" + k, type=Path, required=k != "stock")
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="nds-typed-") as t:
        root = Path(t)
        rom = args.stock or root / "mixed.nds"
        if not args.stock:
            cartridge(rom, [program(0), program(1)], thumb_entries=(True, True))
        result = trial(args, root, rom, args.stock is None)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
