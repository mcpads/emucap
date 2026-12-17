#!/usr/bin/env python3
"""Check Reios PT_LOAD bytes, aliases, SH-4 delay slots and modified guest instructions."""

import argparse
import json
from pathlib import Path
import struct
import subprocess
from maple_response import ENTRY, vblank_guest
from saved_window import capture, launch


def elf(path, fpu=False):
    data = vblank_guest()
    target = ENTRY + 0x680
    bss = ENTRY + 0x800
    ops = []
    literals = []

    def load(reg, value):
        literals.append((len(ops), reg, value))
        ops.append(0)

    def call():
        ops.extend([0x410B, 0x0009])

    if fpu:
        # BSR to the FPSCR exercise at 0x6a0; return here before the normal IRQ body.
        ops.extend([0xB04E, 0x0009])
        for mode in range(4):
            # Distinct PR/SZ combinations, FR alternates with PR.
            value = 0x40001 | ((mode & 1) << 19) | ((mode >> 1) << 20) | ((mode & 1) << 21)
            pos = 0x6A0 + 8 * mode
            pool = 0x6D0 + 4 * mode
            mov = 0xD500 | ((pool - ((pos + 4) & ~3)) // 4)
            struct.pack_into("<4H", data, pos, mov, 0x456A, 0xF020, 0xF02C)
            struct.pack_into("<I", data, pool, value)
        struct.pack_into("<5H", data, 0x6C0, 0x0008, 0x8D00, 0x0009, 0x000B, 0x0009)
    load(1, target)
    load(2, 0x7001)
    ops.append(0x2121)
    call()
    load(2, 0x7002)
    ops.append(0x2121)
    call()
    load(1, target + 0x20000000)
    call()
    load(1, bss)
    ops.extend([0xE20B, 0x2121, 0x7102, 0xE209, 0x2121, 0x71FE])
    call()
    load(1, 0xA05F6900)
    load(2, 1 << 12)
    ops.append(0x2122)
    rte = ENTRY + 0x600 + len(ops) * 2
    ops.extend([0x002B, 0x0009])
    pool = (0x600 + 2 * len(ops) + 3) & ~3
    for i, reg, val in literals:
        ops[i] = 0xD000 | (reg << 8) | ((pool - ((0x600 + i * 2 + 4) & ~3)) // 4)
        struct.pack_into("<I", data, pool, val)
        pool += 4
    assert pool <= 0x680
    struct.pack_into("<" + "H" * len(ops), data, 0x600, *ops)
    struct.pack_into("<3H", data, 0x680, 0x7003, 0x000B, 0x0009)
    ident = b"\x7fELF\x01\x01\x01".ljust(16, b"\0")
    offset = 52 + 3 * 32 + 40
    header = struct.pack(
        "<16sHHIIIIIHHHHHH",
        ident,
        2,
        42,
        1,
        ENTRY + 0x10,
        52,
        52 + 3 * 32,
        9,
        52,
        32,
        3,
        40,
        1,
        0,
    )

    def ph(offset, vaddr, file, mem):
        return struct.pack("<8I", 1, offset, vaddr, 0, file, mem, 7, 2)

    headers = (
        ph(offset, ENTRY, len(data), len(data))
        + ph(offset + len(data), target + 0x20000000, 2, 2)
        + ph(0, bss, 0, 8)
    )
    path.write_bytes(header + headers + bytes(40) + data + struct.pack("<H", 0x7001))
    return target, bss, rte, offset + len(data)


def lookup(args, ref, path, pc, ok=True):
    q = subprocess.run(
        [
            args.lookup,
            "lookup-dc-elf-fetch",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
            "--elf",
            path,
            "--address",
            hex(pc),
        ],
        capture_output=True,
        text=True,
    )
    if not ok:
        assert q.returncode, q.stdout
        return q.stderr.strip()
    assert q.returncode == 0, q.stderr
    result = json.loads(q.stdout)
    assert result["native_last_writer_observed"] is False
    return result


def main(args):
    args.output.mkdir(parents=True, exist_ok=False)
    args.media = args.output / "guest.elf"
    target, bss, rte, offset = elf(args.media)
    args.content = args.media
    args.frame = 30
    args.runtime_paths = set()
    if args.ref:
        ref = json.loads(args.ref.read_text())
    else:
        with launch(args, "source") as (w, debug, folder):
            ref = capture(debug, folder, 1)
            assert ref["integrity"] == "complete" and ref["dropped"] == 0
        (args.output / "ref.json").write_text(json.dumps(ref) + "\n")
    result = {}
    for name, address in (
        ("target", target),
        ("alias", target + 0x20000000),
        ("bss", bss),
        ("delay", target + 4),
        ("rte_delay", rte + 2),
        ("unknown", 0x0C010680),
    ):
        r = lookup(args, ref, args.media, address)
        coord = r["initial_load"]
        expected = {
            ("target", 0, True),
            ("target", 0, False),
            ("alias", 0, False),
            ("bss", 0, False),
            ("delay", 1, True),
            ("rte_delay", 2, True),
        }
        actual = {(name, g["slot_kind"], g["load_matches"]) for g in r["observations"]}
        assert actual == {e for e in expected if e[0] == name}, (name, r)
        if name in ("target", "alias"):
            assert coord["candidate_segments"] == [2, 2]
            assert coord["load_opcode"] == 0x7001 and [
                b["offset"] for b in coord["bytes"]
            ] == [offset, offset + 1]
        if name == "bss":
            assert (
                coord["bytes"] == [{"kind": "zero_fill", "segment": 2}] * 2
                and coord["load_opcode"] == 0
            )
        if name == "unknown":
            assert coord["bytes"] == [{"kind": "unresolved"}] * 2 and r["hits"] == 0
        assert coord["elf_entry"] != coord["reios_boot_pc"] == ENTRY
        result[name] = r
    changed = args.output / "changed.elf"
    raw = bytearray(args.media.read_bytes())
    raw[-1] ^= 1
    changed.write_bytes(raw)
    result["changed_refusal"] = lookup(args, ref, changed, target, False)
    assert "differs from managed content" in result["changed_refusal"]
    (args.output / "summary.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "output", "lookup"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--native", type=Path)
    p.add_argument("--ref", type=Path)
    main(p.parse_args())
