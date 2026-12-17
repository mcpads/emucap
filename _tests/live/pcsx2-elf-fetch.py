#!/usr/bin/env python3
"""Capture the same EE ELF branch delay slot before and after a controlled RAM write."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import struct

archive = importlib.import_module("pcsx2-ee-marked")
guest = importlib.import_module("pcsx2-ee-recording")


def retail(a):
    name, raw = archive.title_elf(a.retail_iso)
    entry = struct.unpack_from("<I", raw, 24)[0]
    image = a.output / (name + ".elf")
    image.write_bytes(raw)
    _, loads = archive.title_program(a.retail_iso)
    blocks = importlib.import_module("pcsx2-ee-blocks")
    with archive.launch(a, a.output / "retail", image) as w:
        # Managed PCSX2 can finish its fast boot before the first pause.
        for _ in range(5):
            ref = archive.capture(w, a.output, 1)
            sample = None
            for _, _, row in blocks.full_rows(ref):
                pc, opcode = struct.unpack_from("<2Q", row)
                if any(
                    va <= pc <= va + len(data) - 4
                    and struct.unpack_from("<I", data, pc - va)[0] == opcode
                    for va, data in loads
                ):
                    sample = (pc, opcode)
                    break
            if sample:
                break
            w.call("step", dict(unit="frames", count=30))
        else:
            raise AssertionError(
                "no executed BOOT2 PT_LOAD address in the captured windows"
            )
    pc, opcode = sample
    result = json.loads(
        subprocess.check_output(
            [
                a.lookup,
                "lookup-ps2-elf-fetch",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--elf",
                image,
                "--address",
                hex(pc),
            ]
        )
    )
    assert (
        result["nominal_load"]["original_opcode"] == opcode
        and result["matched"]["count"] > 0
    )
    print(json.dumps(dict(boot2=name, entry=entry, result=result), indent=2))


def quadword_load(a, image):
    fence = importlib.import_module("pcsx2-elf-entry").FENCE
    with archive.launch(a, a.output / "quadword", image, elf_entry=True) as w:
        first = w.call("status")["launch_start"]
        assert first["pc"] == guest.ENTRY
        ref = archive.debug(w, "record_window", dict(
            frames=1, origin="launch_first_instruction",
            event_classes=["frame_boundary", archive.BLOCK, fence, "frame_completed"],
            output_root=str(a.output), limits=dict(max_host_ms=120000),
        ))
        assert ref["integrity"] == "complete", ref
    cmd = [a.lookup, "lookup-ps2-elf-fetch", ref["bundle_path"],
           "--manifest-sha256", ref["manifest_sha256"], "--elf", image,
           "--address", hex(guest.ENTRY + 4), "--typed-ordinal", str(first["ordinal"] + 1)]
    typed = json.loads(subprocess.check_output(cmd))["typed_dispatch"]
    change, = typed["gpr_changes_to_next_dispatch"]
    assert change["index"] == 12 and change["after"] == f"{guest.HI:016x}{guest.LO:016x}"
    assert typed["media_relation"] == "matches_load_image"
    assert typed["following_dispatches"][0]["pc"] == guest.ENTRY + 8
    return typed


def main(a):
    a.output.mkdir(parents=True, exist_ok=True)
    if a.retail_iso:
        return retail(a)
    image = a.output / "branch.elf"
    addr = guest.LOOP + 4
    if not a.reuse:
        guest.fixture(image)
        with archive.launch(a, a.output / "launch", image) as w:
            for _ in range(12):
                live = w.call(
                    "read_memory", dict(address=guest.LOOP, length=24, memory_type="ee")
                )
                if live["hex"] == struct.pack("<6I", *guest.WORDS).hex():
                    break
                w.call("step", dict(unit="frames", count=60))
            else:
                raise AssertionError("guest loop not installed")
            refs = []
            for edited in (False, True):
                if edited:
                    w.call(
                        "write_memory",
                        dict(
                            address=addr,
                            hex=struct.pack("<I", 0x25290003).hex(),
                            memory_type="ee",
                        ),
                    )
                refs.append(archive.capture(w, a.output, 1))
        (a.output / "refs.json").write_text(json.dumps(refs, indent=2) + "\n")
    if a.capture_only:
        return
    refs = json.loads((a.output / "refs.json").read_text())
    summary = []
    for idx, ref in enumerate(refs):
        cmd = [
            a.lookup,
            "lookup-ps2-elf-fetch",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
            "--elf",
            image,
            "--address",
            hex(addr),
        ]
        result = json.loads(subprocess.check_output(cmd))
        assert result["nominal_load"]["byte_offsets"] == list(range(0x2004, 0x2008))
        assert result["nominal_load"]["original_opcode"] == guest.WORDS[1]
        group = result["differed" if idx else "matched"]
        assert group["count"] == result["selected_delay_slots"] > 0, result
        assert group["first"]["opcode"] == (0x25290003 if idx else guest.WORDS[1])
        ordinal = group["first"]["ordinal"]
        typed = json.loads(subprocess.check_output(cmd + ["--typed-ordinal", str(ordinal)]))["typed_dispatch"]
        relation = "differs_from_load_image" if idx else "matches_load_image"
        assert typed["media_relation"] == relation and typed["at"]["delay_slot"]
        assert typed["instruction_bytes"] == list(group["first"]["opcode"].to_bytes(4, "little"))
        # BNEL zero,zero skips its slot. Check the successor independently in EIB1.
        branch_pc = guest.LOOP + 8
        branch = json.loads(subprocess.check_output(cmd[:-1] + [hex(branch_pc), "--typed-ordinal", str(ordinal+1)]))["typed_dispatch"]
        flow = branch["static_control"]
        assert flow["delay_slot_execution"] == "when_transfer_occurs"
        assert flow["delay_slot_pc"] == branch_pc + 4 and flow["fallthrough_pc"] == branch_pc + 8
        assert branch["following_dispatches"][0]["pc"] == branch_pc + 8
        assert not branch["following_dispatches"][0]["delay_slot"]
        blocks = importlib.import_module("pcsx2-ee-blocks")
        selected = []
        for n, _, state in blocks.full_rows(ref):
            if n < ordinal:
                continue
            selected.append(struct.unpack_from("<2Q", state, 24 + 16 * 9))
            if len(selected) == 2:
                break
        (before, high), (after, next_high) = selected
        low_result = (before + (3 if idx else 1)) & 0xffffffff
        signed_result = struct.unpack("<i", struct.pack("<I", low_result))[0] & 0xffffffffffffffff
        assert after == signed_result and next_high == high
        changes = typed["gpr_changes_to_next_dispatch"]
        assert changes == [dict(index=9, before=f"{high:016x}{before:016x}", after=f"{next_high:016x}{after:016x}")]
        result.update(typed_dispatch=typed, branch_likely=branch, r9_before_after=selected)
        summary.append(result)
    if not a.reuse:
        summary[0]["quadword_load"] = quadword_load(a, image)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "lookup", "output", "bios"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--capture-only", action="store_true")
    p.add_argument("--retail-iso", type=Path)
    p.add_argument("--reuse", action="store_true")
    a = p.parse_args()
    a.native = None
    main(a)
