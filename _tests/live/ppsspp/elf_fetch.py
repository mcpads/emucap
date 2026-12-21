"""Compare PPSSPP interpreter opcodes with a fixed-address ELF and its enclosing PBP."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from dispatch_recording import OP, ROOT, Witness, free_port
from elf_module_forgery import check as reject_forged_map

SOURCE = ROOT / "adapters/ppsspp/work/ppsspp/pspautotests/demos"
ENTRY, ROUTINE, BUFFER, WAIT = 0x089000E4, 0x08900300, 0x08907E40, 0x089062AC
FIRST, SECOND = 0x24020007, 0x24020009


def fixture(original, output):
    image = bytearray(original.read_bytes())
    base = struct.unpack_from("<I", image, 32)[0] if image[:4] == b"\0PBP" else 0
    assert struct.unpack_from("<I", image, base + 24)[0] == ENTRY
    assert struct.unpack_from("<I", image, base + 0x7544)[0] == 0x0E20F177
    struct.pack_into(
        "<I", image, base + 0x7544, 0x984C27E7
    )  # sceDisplayWaitVblankStart

    def li(reg, val):
        return [
            0x3C000000 | reg << 16 | val >> 16,
            0x34000000 | reg << 21 | reg << 16 | val & 0xFFFF,
        ]

    jalr = 0x0200F809  # jalr ra,s0
    # Zero C000, supply the constant one for S.x, mask D.y, then add twice.
    code = [0xD0060080, 0xDC0010E5, 0xDE000200, 0x60000080, 0x60000080]
    code += li(16, ROUTINE) + li(17, BUFFER)
    code += [jalr, 0, 0xAE220010] + li(8, SECOND) + [0xAE080000, jalr, 0, 0xAE220014]
    code += li(16, ROUTINE | 0x40000000) + [jalr, 0, 0xAE220018]
    # Execute three instructions assembled in the zero-filled part of the load segment.
    code += (
        [0xAE280000] + li(8, 0x03E00008) + [0xAE280004, 0x02208021, jalr, 0, 0xAE22001C]
    )
    delay = ENTRY + len(code) * 4
    code += [0x0C000000 | (WAIT >> 2), 0, 0x08000000 | (delay >> 2), 0]

    def put(pc, words):
        struct.pack_into(
            "<" + "I" * len(words), image, base + 0x1000 + (pc - 0x08900000), *words
        )

    put(ENTRY, code)
    put(ROUTINE, [FIRST, 0x03E00008, 0])
    output.write_bytes(image)


def check_interval(ref, image, result):
    # Both controller samples have one loadable segment. Recompute each observed
    # word directly from that segment, including its zero-filled tail.
    data = image.read_bytes()
    base = result["executable_offset"]
    header = base + struct.unpack_from("<I", data, base + 28)[0]
    kind, pos, start, _, size, memory_size = struct.unpack_from("<6I", data, header)
    start += result.get("primary_module", {}).get("load_bias", 0)
    assert kind == 1 and struct.unpack_from("<H", data, base + 44)[0] == 1
    initial = data[base + pos : base + pos + size] + bytes(memory_size - size)
    counts = dict(matching_dispatches=0, differing_dispatches=0, unmapped_dispatches=0)
    first_vector_words = []
    for path in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
        with path.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] != OP:
                    continue
                p = event["payload"]
                if p["ordinal"] in (3, 4, 5):
                    first_vector_words.append(struct.unpack_from("<I", bytes.fromhex(p["vfpu_bits_le"]))[0])
                delta = (p["pc"] & 0x3FFFFFFF) - start
                if 0 <= delta <= len(initial) - 4:
                    word = struct.unpack_from("<I", initial, delta)[0]
                    key = (
                        "matching_dispatches"
                        if word == p["opcode"]
                        else "differing_dispatches"
                    )
                else:
                    key = "unmapped_dispatches"
                counts[key] += 1
    assert counts == {k: result[k] for k in counts}
    assert sum(counts.values()) == result["instruction_records"]
    return first_vector_words


def run(args, root, image, modified, with_module=False):
    work = root / (image.name + "-launch")
    work.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(work / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_PSP_BRIDGE_BIN=str(args.bin / "emucap-ppsspp-bridge"),
    )
    env.pop("EMUCAP_PPSSPP_BIN", None)
    if args.native:
        env["EMUCAP_PPSSPP_BIN"] = str(args.native.resolve(strict=True))
    w = Witness(work, env, args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system="psp",
                content_path=str(image),
                execution_profile="repeatable",
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        status = w.call("status")
        fence = (
            "psp_allegrex_module_launch_fence"
            if with_module
            else "psp_allegrex_launch_fence"
        )
        classes = ["frame_boundary", OP, fence, "frame_completed"]
        entry = status["launch_start"]["pc"]

        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    frames=1,
                    origin="launch_first_instruction",
                    require_repeatable=True,
                    event_classes=classes,
                    limits=dict(max_host_ms=120000),
                    output_root=str(work),
                ),
            ),
        )
        assert ref["integrity"] == "complete", ref
        if modified:
            data = w.call(
                "read_memory",
                dict(memory_type="main", address=BUFFER + 16 - 0x08800000, length=16),
            )
            assert struct.unpack("<4I", bytes.fromhex(data["hex"])) == (7, 9, 9, 9), (
                data
            )
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()

    def lookup(pc, file=image, digest=ref["manifest_sha256"], reject=None, ordinal=None):
        result = subprocess.run(
            [
                args.cli,
                "lookup-psp-elf-fetch",
                ref["bundle_path"],
                "--manifest-sha256",
                digest,
                "--image",
                file,
                "--address",
                hex(pc),
                *(["--typed-ordinal", str(ordinal)] if ordinal is not None else []),
            ],
            capture_output=True,
            text=True,
        )
        if reject:
            assert result.returncode and reject in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    at = lookup(entry, ordinal=0)
    first_vector_words = check_interval(ref, image, at)
    first = min(
        (at[k]["first"] for k in ("matched", "differed") if at[k]["count"]),
        key=lambda row: row["ordinal"],
    )
    assert (
        first["ordinal"] == 0
        and at["image_sha256"] == hashlib.sha256(image.read_bytes()).hexdigest()
    )
    assert at["typed_dispatch"]["instruction_bytes"] == list(first["opcode"].to_bytes(4, "little"))
    start = at["executable_offset"]
    runtime = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())[
        "runtime"
    ]
    summary = dict(
        server=status["server_build"],
        emulator=runtime["emulator_build"],
        patchset=runtime["emulator_patchset_sha256"],
        entry=at,
    )
    if with_module:
        module = at["primary_module"]
        index = work / "campaign.jsonl"
        scope = dict(origin="launch_first_instruction", f_start=0, f_end=1)
        index.write_text(
            json.dumps(scope)
            + "\n"
            + json.dumps({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            + "\n"
        )
        campaign = json.loads(
            subprocess.check_output([args.cli, "verify-instruction-campaign", index])
        )
        assert campaign["psp_launch_module"] == dict(f_end=1, module=module)
        header_entry = struct.unpack_from("<I", image.read_bytes(), start + 24)[0]
        assert module["entry_pc"] == entry == module["load_bias"] + header_entry
        expected = next(
            s
            for s in module["segments"]
            if s["address"] <= entry < s["address"] + s["file_size"]
        )
        assert (
            at["load_bytes"][0]["offset"]
            == start + expected["file_offset"] + entry - expected["address"]
        )
    else:
        assert entry == ENTRY and at["load_bytes"][0]["offset"] == start + 0x10E4
    if with_module and args.refuse_forgery:
        summary["refused"] = reject_forged_map(
            args.cli, Path(ref["bundle_path"]), image, entry
        )
    if modified:
        addr = lookup(ROUTINE)
        alias = lookup(ROUTINE | 0x40000000)
        bss = lookup(BUFFER)
        assert (addr["matched"]["count"], addr["differed"]["count"]) == (1, 1)
        assert (
            addr["matched"]["first"]["opcode"],
            addr["differed"]["first"]["opcode"],
        ) == (FIRST, SECOND)
        assert (
            alias["load_bytes"] == addr["load_bytes"]
            and alias["differed"]["first"]["opcode"] == SECOND
        )
        assert bss["initial_word"] == 0 and bss["differed"]["first"]["opcode"] == SECOND
        assert all(x["source"] == "zero_fill" for x in bss["load_bytes"])
        wrong = bytearray(image.read_bytes())
        wrong[-1] ^= 1
        other = work / "changed"
        other.write_bytes(wrong)
        lookup(ENTRY, other, reject="differs from the primary launch image")
        lookup(ENTRY, digest="0" * 64, reject="digest-bound")
        assert first_vector_words == [0, 0x3F800000, 0x40000000]
        vectors = [lookup(ENTRY + 4 * i, ordinal=i)["typed_dispatch"] for i in (3, 4)]
        assert [v["vfpu_prefix_words"] for v in vectors] == [[0x10E5, 0xE4, 0x200], [0xE4, 0xE4, 0]]
        for v, writes in zip(vectors, (1, 2)):
            assert sum(a["kind"] == "write" and "VfpuVectorLane" in a["location"] for a in v["static_accesses"]) == writes
            assert v["static_control"]["fallthrough_pc"] == v["following_dispatches"][0]["pc"]
        a = alias["differed"]["first"]["ordinal"]
        patched = lookup(alias["pc"], ordinal=a)["typed_dispatch"]
        ret = lookup(alias["pc"] + 4, ordinal=a + 1)["typed_dispatch"]
        assert patched["instruction_bytes"] == list(SECOND.to_bytes(4, "little"))
        assert patched["media_relation"] == "differs_from_load_image"
        assert patched["gpr_changes_to_next_dispatch"] == []  # r2 already holds 9.
        slot, resumed = ret["following_dispatches"]
        assert ret["static_control"]["delay_slot_pc"] == slot["pc"] == alias["pc"] + 8
        assert slot["delay_slot"] and not resumed["delay_slot"] and resumed["pc"] != alias["pc"] + 12
        lookup(alias["pc"], ordinal=a + 1, reject="differs from requested address")
        summary.update(routine=addr, uncached=alias, zero_fill=bss,
                       vectors=vectors, observed_s000=first_vector_words, rewritten=patched, delay_slot=ret)
    return summary


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument(
        "--stock",
        action="store_true",
        help="Also run the unmodified controller sample.",
    )
    p.add_argument("--native", type=Path, help="Explicit candidate PPSSPP executable.")
    p.add_argument(
        "--module-image",
        type=Path,
        action="append",
        help="Check loaded segments and every dispatch of a one-segment ELF/PRX/PBP.",
    )
    p.add_argument(
        "--refuse-forgery",
        action="store_true",
        help="Mutate primary loader identity and offsets in resealed module archives.",
    )
    args = p.parse_args()
    results = {}
    with tempfile.TemporaryDirectory(prefix="emucap-psp-elf-") as temp:
        root = Path(temp).resolve()
        for supplied in args.module_image or []:
            image = supplied.resolve(strict=True)
            results[image.name] = run(args, root, image, False, with_module=True)
        for ext in [] if args.module_image else ["elf", "pbp"]:
            original = SOURCE / ("controller." + ext)
            image = root / ("overwrite." + ext)
            fixture(original, image)
            results[ext] = run(args, root, image, True)
            if args.stock:
                results["stock_" + ext] = run(args, root, original, False)
    args.output.write_text(json.dumps(results, indent=2) + "\n")
