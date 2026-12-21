#!/usr/bin/env python3
"""Decode the opcodes actually selected by the SH-4 in a temporary standalone ELF."""
import argparse
import hashlib
import shutil
import json
from pathlib import Path
import subprocess
import tempfile

from elf_fetch import ENTRY, elf
from saved_window import capture, launch, OP


def run(args, root):
    args.output, args.media = root, root / "typed.elf"
    target, _, rte, _ = elf(args.media, fpu=True)
    args.content, args.frame, args.runtime_paths = args.media, 30, set()
    with launch(args, "source") as (_, debug, folder):
        ref = capture(debug, folder, 1)
        assert ref["integrity"] == "complete" and ref["dropped"] == 0
    bundle = Path(ref["bundle_path"])
    rows = [
        event["payload"]
        for p in sorted((bundle / "events").glob("*.ndjson"))
        for line in p.read_text().splitlines()
        if (event := json.loads(line))["class"] == OP
    ]

    def decode(ordinal, digest=ref["manifest_sha256"], good=True, source=bundle):
        p = subprocess.run(
            [
                args.cli,
                "decode-dc-elf-fetch",
                source,
                "--manifest-sha256",
                digest,
                "--elf",
                args.media,
                "--ordinal",
                str(ordinal),
            ],
            capture_output=True,
            text=True,
        )
        assert (p.returncode == 0) == good, (p.stdout, p.stderr)
        return json.loads(p.stdout) if good else p.stderr

    def at(pc):
        return decode(next(r["ordinal"] for r in rows if r["pc"] == pc))

    modes = []
    for i in range(4):
        a, b = (at(ENTRY + 0x6A0 + 8 * i + k) for k in (4, 6))
        assert a["load_matches"] and b["load_matches"]
        m = a["meaning"]
        assert m["profile"] == f"sh4-pr{i&1}-sz{i>>1}-le" and m[
            "alternate_float_bank"
        ] == bool(i & 1)
        modes.append([m["profile"], m["instruction"], b["meaning"]["instruction"]])
    assert modes[0][1] != modes[1][1] and modes[0][2] != modes[2][2]
    branch = at(ENTRY + 0x600)
    assert branch["meaning"]["direct_target_pc"] == ENTRY + 0x6A0
    assert branch["meaning"]["return_site_pc"] == ENTRY + 0x604
    assert branch["observed_delay_slot"]["pc"] == ENTRY + 0x602
    for pc, kind, action in [
        (target + 4, 1, "return"),
        (rte + 2, 2, "exception_return"),
    ]:
        slot = at(pc)
        assert slot["dispatch"]["slot"] == kind
        parent = decode(slot["observed_slot_owner"]["ordinal"])
        assert (
            parent["observed_delay_slot"] == slot["dispatch"]
            and parent["meaning"]["action"] == action
        )
    untaken = at(ENTRY + 0x6C2)
    assert untaken["observed_delay_slot"] is None
    assert untaken["observed_untaken_sequential"]["pc"] == ENTRY + 0x6C4
    changed = next(r for r in rows if r["pc"] == target and r["opcode"] == 0x7002)
    assert not decode(changed["ordinal"])["load_matches"]
    assert "outside" in decode(2**63, good=False)
    assert "digest" in decode(rows[0]["ordinal"], "0" * 64, False)
    negatives = []
    for key, value, pc, reason in [
        ("opcode", 65535, ENTRY + 0x6A4, "unsupported SH-4 opcode"),
        ("fpscr", 262147, ENTRY + 0x6A4, "unsupported SH-4 FPSCR"),
        ("slot_kind", 1, rte + 2, "invalid SH-4 fetch/execute SR"),
        ("slot_kind", 0, target + 4, "lost its native slot tag"),
    ]:
        with tempfile.TemporaryDirectory() as scratch:
            copy = Path(scratch) / bundle.name
            shutil.copytree(bundle, copy)
            manifest = copy / "manifest.json"
            m = json.loads(manifest.read_bytes())
            (member,) = [x for x in m["members"] if x["role"] == "events"]
            f = copy / member["path"]
            data = f.read_bytes()
            lines = data.splitlines(keepends=True)
            for i, line in enumerate(lines):
                event = json.loads(line)
                payload = event["payload"]
                if event["class"] == OP and payload["pc"] == pc:
                    payload[key] = value
                    lines[i] = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    assert len(lines[i]) == len(line)
                    break
            else:
                raise AssertionError(pc)
            data = b"".join(lines)
            f.write_bytes(data)
            member["sha256"] = hashlib.sha256(data).hexdigest()
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            err = decode(
                payload["ordinal"],
                hashlib.sha256(manifest.read_bytes()).hexdigest(),
                False,
                copy,
            )
            assert reason in err, err
            negatives.append(reason)
    return dict(
        resealed_refusals=negatives,
        modes=modes,
        dispatches=len(rows),
        branch=branch,
        changed_opcode=changed["opcode"],
        rte_slot=at(rte + 2),
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    for name in ("repo", "bin", "cli", "output", "native"):
        p.add_argument("--" + name, type=Path, required=name != "native")
    a = p.parse_args()
    path = a.output
    with tempfile.TemporaryDirectory(prefix="dc-typed-") as temp:
        result = run(a, Path(temp))
    path.write_text(json.dumps(result, indent=2) + "\n")
