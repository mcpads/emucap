"""Run the native standalone PS-X EXE loader, then observe an overwritten RAM opcode."""

import argparse
import importlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from host_identity import ROOT

save = importlib.import_module("psx-save-first-dispatch")
base = importlib.import_module("psx-instruction-recording")
cop = save.cop
INITIAL = 0x24020007
PATCHED = 0x24020009


def firmware(root):
    exe, fw, _ = base.fixture(root)
    # The real standalone loader installs a trampoline at BIOS offset 0x6990.
    # Start there using our generated BIOS so the native code copies the EXE text.
    bios = bytearray(512 * 1024)
    struct.pack_into("<2I", bios, 0, 0x08000000 | ((0xBFC06990 >> 2) & 0x03FFFFFF), 0)
    for f in fw.glob("*.bin"):
        f.write_bytes(bios)
    return exe, fw


def fixture(exe, entry, target):
    image = bytearray(0x1000)
    image[:8] = b"PS-X EXE"
    struct.pack_into("<4I", image, 0x10, entry, 0, entry, 0x800)
    jalr = (16 << 21) | (31 << 11) | 9
    code = cop.imm(16, target) + cop.imm(17, entry + 0x300)
    code += [jalr, 0, cop.sw(2, 17, 0)]
    code += cop.imm(9, PATCHED) + [cop.sw(9, 16, 0), jalr, 0, cop.sw(2, 17, 4)]
    code += cop.imm(16, target + 0x200000) + [jalr, 0, cop.sw(2, 17, 8)]
    code += [0x2401000D, 0x24020007]
    # A divider-dependent loop leaves enough room for the native loader in this field.
    code += [0x0022001B, 0x00001812] * 12 + [0x1000FFE7, 0x24210001]
    struct.pack_into("<" + "I" * len(code), image, 0x800, *code)
    struct.pack_into("<3I", image, 0x900, INITIAL, cop.jr(31), 0)
    exe.write_bytes(image)


def lookup(args, ref, exe, address, reject=None, ordinal=None):
    command = [
        args.cli,
        "lookup-psx-exe-fetch",
        ref["bundle_path"],
        "--manifest-sha256",
        ref["manifest_sha256"],
        "--exe",
        exe,
        "--address",
        hex(address),
    ]
    if ordinal is not None:
        command.extend(["--typed-ordinal", str(ordinal)])
    result = subprocess.run(command, text=True, capture_output=True)
    if reject:
        assert result.returncode and reject in result.stderr, result.stderr
        return
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def record(w, root, origin):
    status = w.call("status")
    ref = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=dict(
                origin=origin,
                frames=1,
                output_root=str(root),
                event_classes=[
                    "frame_boundary",
                    "psx_cpu_instruction",
                    "psx_instruction_fence",
                    "frame_completed",
                ],
            ),
        ),
    )
    assert ref["integrity"] == "complete", ref
    return ref


def generated(args, root):
    exe, fw = firmware(root)
    entry = 0xA01FFFF0 if args.wrap else 0xA0010000
    target = entry + 0x100
    fixture(exe, entry, target)
    with save.launch(args, root / "source", exe, fw) as w:
        ref = record(w, root, "reset_release")
        ram = w.call(
            "read_memory",
            dict(memory_type="ram", address=(entry + 0x300) & 0x1FFFFF, length=12),
        )["hex"]
        assert struct.unpack("<3I", bytes.fromhex(ram)) == (7, 9, 9), ram
    at = lookup(args, ref, exe, target)
    assert at["text_file_offset"] == 0x900 and at["text_opcode"] == INITIAL
    assert at["matched"]["count"] == at["differed"]["count"] == 1
    assert at["matched"]["first"]["ordinal"] < at["differed"]["last"]["ordinal"]
    assert at["differed"]["first"]["opcode"] == PATCHED
    changed_ordinal = at["differed"]["first"]["ordinal"]
    rewritten = lookup(args, ref, exe, target, ordinal=changed_ordinal)["typed_dispatch"]
    assert rewritten["instruction_bytes"] == list(PATCHED.to_bytes(4, "little"))
    assert rewritten["media_relation"] == "differs_from_exe_text"
    assert rewritten["gpr_changes_to_next_dispatch"] == [dict(index=2, before="00000007", after="00000009")]
    assert any(a["kind"] == "write" and not a["conditional"] for a in rewritten["static_accesses"])
    ret = lookup(args, ref, exe, target + 4, ordinal=changed_ordinal + 1)["typed_dispatch"]
    slot, resumed = ret["following_dispatches"]
    assert ret["static_control"]["delay_slot_pc"] == slot["pc"] == target + 8
    assert ret["static_control"]["delay_slot_execution"] == "always"
    assert slot["ordinal"] == changed_ordinal + 2 and resumed["pc"] != target + 12
    lookup(args, ref, exe, target, "differs from requested address", changed_ordinal + 1)
    lookup(args, ref, exe, target, "outside recorded interval", 2**64 - 1)
    mirror = lookup(args, ref, exe, target + 0x200000)
    assert (
        mirror["text_file_offset"] == 0x900 and mirror["ram_offset"] == at["ram_offset"]
    )
    assert (
        mirror["matched"]["count"] == 0
        and mirror["differed"]["first"]["opcode"] == PATCHED
    )
    bios = lookup(args, ref, exe, 0xBFC00000)
    assert bios["outside_text"]["count"] == 1 and bios["text_file_offset"] is None
    other = bytearray(exe.read_bytes())
    other[0x900] ^= 1
    changed = root / "changed.exe"
    changed.write_bytes(other)
    lookup(args, ref, changed, target, "differs from the primary launch image")
    lookup(args, dict(ref, manifest_sha256="0" * 64), exe, target, "digest-bound")
    lookup(args, ref, exe, target + 1, "word-aligned")
    return dict(
        target=at,
        rewritten_dispatch=rewritten,
        return_dispatch=ret,
        ram_mirror=mirror,
        bios=bios,
        guest_words=[7, 9, 9],
        refused=["image", "manifest", "unaligned"],
    )


def standalone(args, root):
    exe = args.executable.resolve(strict=True)
    fw = args.firmware or firmware(root)[1]
    image = exe.read_bytes()
    entry, _, load = struct.unpack_from("<3I", image, 0x10)
    offset = ((entry - load) & 0x1FFFFF) + 0x800
    (expected,) = struct.unpack_from("<I", image, offset)
    path = root / "entry.mcs"
    with save.launch(args, root / "source", exe, fw) as w:
        bp = w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="cpu",
                start=entry,
                end=entry,
                pause_on_hit=True,
            ),
        )["id"]
        w.call("step", dict(count=600, unit="frames"))
        w.call("clear_breakpoint", dict(id=bp))
        assert w.call("get_state")["state"]["g0.PC"] == entry
        w.call("save_state", dict(path=str(path)))
    declare = importlib.import_module("psx-external-save").declare
    decl = declare(args, root, path, exe, fw, "cpu")
    capture = importlib.import_module("psx-pad-archive").capture
    with save.launch(args, root / "limited", exe, fw) as w:
        partial = capture(
            w,
            root,
            "external_save_alignment",
            1,
            save_start=decl,
            limits={"max_events": 8},
            expect_complete=False,
        )
        lookup(
            args, partial, exe, entry, "trace did not complete its requested interval"
        )
    with save.launch(args, root / "restored", exe, fw) as w:
        ref = capture(
            w,
            root,
            "external_save_alignment",
            1,
            save_start=decl,
            limits={"max_host_ms": 30000},
        )
    result = lookup(args, ref, exe, entry, ordinal=0)
    typed = result["typed_dispatch"]
    assert typed["media_relation"] == "matches_exe_text"
    assert typed["instruction_bytes"] == list(image[offset:offset + 4])
    assert typed["at"]["pc"] == entry and typed["at"]["ordinal"] == 0
    assert (
        result["text_file_offset"] == offset
        and result["matched"]["first"]["opcode"] == expected
    )
    assert result["matched"]["first"]["ordinal"] == 0
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument(
        "--executable",
        type=Path,
        help="Qualify a supplied standalone game executable at its own entry.",
    )
    p.add_argument(
        "--firmware", type=Path, help="Directory with the PSX BIOS for that executable."
    )
    p.add_argument(
        "--wrap",
        action="store_true",
        help="Load the generated text across the 2 MiB RAM mirror boundary.",
    )
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="psx-exe-fetch-") as tmp:
        result = (standalone if args.executable else generated)(
            args, Path(tmp).resolve()
        )
    args.output.write_text(json.dumps(result, indent=2) + "\n")
