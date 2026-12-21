#!/usr/bin/env python3
"""Check real returned 68000 extension words, discarded prefetch, and RAM operands."""
import argparse
import json
import runpy
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path
from host_identity import file_digest

BASE = runpy.run_path(str(Path(__file__).with_name("md-cartridge-fetch.py")))
CLASSES = [
    "frame_boundary",
    "md_stream_instruction_fence",
    "md_stream_instruction",
    "frame_completed",
]


def generated(rom):
    BASE["SUPPORT"]["fixture"](rom)
    data = bytearray(rom.read_bytes())
    # Two actually consumed absolute-long address words. BRA.s also fetches
    # the skipped word. Copy MOVE.W #$1234,D0 + RTS to RAM and execute them.
    code = bytes.fromhex(
        "4ab9 00a1 0008 6002 4afc 23fc 303c 1234 00ff 0100 "
        "33fc 4e75 00ff 0104 4eb9 00ff 0100 4e72 2700"
    )
    data[0x200 : 0x200 + len(code)] = code
    struct.pack_into(
        ">H",
        data,
        0x18E,
        sum(n for n, in struct.iter_unpack(">H", data[512:])) & 0xFFFF,
    )
    rom.write_bytes(data)


def forge(cli, bundle, root):
    path = root / "forged"
    shutil.copytree(bundle, path)
    manifest = path / "manifest.json"
    m = json.loads(manifest.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    segment = path / member["path"]
    events = [json.loads(line) for line in segment.read_bytes().splitlines()]
    row = next(e["payload"] for e in events if e["class"] == CLASSES[2])
    data = bytearray.fromhex(row["stream_le"])
    data[13] ^= 1  # returned operand, unchanged bus and ordinal
    row["stream_le"] = data.hex()
    segment.write_text(
        "".join(json.dumps(e, separators=(",", ":")) + "\n" for e in events)
    )
    m["counters"]["bytes"] = member["bytes"] = segment.stat().st_size
    member["sha256"] = file_digest(segment)
    manifest.write_text(json.dumps(m, separators=(",", ":")))
    r = subprocess.run(
        [
            cli,
            "verify-instruction-trace",
            path,
            "--manifest-sha256",
            file_digest(manifest),
        ],
        capture_output=True,
        text=True,
    )
    assert (
        r.returncode and "native MD cartridge fetch count or digest differs" in r.stderr
    ), r
    return r.stderr.strip()


def run(args, rom, work, generated_guest):
    path, result, launch = BASE["capture"](
        args.repo, args.bin, work / "capture", rom, args.binary, CLASSES
    )
    cli = args.bin / "emucap"

    def lookup(pc, ordinal):
        return [
            cli,
            "lookup-md-cartridge-fetch",
            path,
            "--rom",
            rom,
            "--manifest-sha256",
            result["manifest_sha256"],
            "--address",
            hex(pc),
            "--typed-ordinal",
            str(ordinal),
        ]

    def read(pc, ordinal):
        return json.loads(subprocess.check_output(lookup(pc, ordinal)))

    first = read(0x200, 0)
    row = first["instruction"]
    assert (
        row["typed"]["encoded_hex"] == "4ab900a10008"
        and row["all_instruction_words_match_cartridge"]
    ), row
    assert [w["bus_address"] for w in row["stream_reads"]] == [0x202, 0x204], row
    assert first["observed_successor"]["pc"] == 0x206, first
    bad = subprocess.run(lookup(0x202, 0), capture_output=True, text=True)
    assert bad.returncode and "different bus PC" in bad.stderr, bad
    proof = dict(
        host=launch["host_build"],
        server_binary_sha256=file_digest(args.bin / "emucap-mcp"),
        first=first,
        wrong_pc_rejected=True,
    )
    if generated_guest:
        branch = read(0x206, 1)
        b = branch["instruction"]
        assert (
            b["typed"]["encoded_hex"] == "6002"
            and len(b["stream_reads"]) == 1
            and b["stream_reads"][0]["discarded"]
        ), b
        assert (
            b["stream_reads"][0]["returned_word"] == 0x4AFC
            and branch["observed_successor"]["pc"] == 0x20A
        ), branch
        ram = read(0xFF0100, 5)
        assert (
            ram["instruction"]["typed"]["encoded_hex"] == "303c1234"
            and not ram["instruction"]["all_instruction_words_match_cartridge"]
        ), ram
        assert ram["instruction"]["stream_reads"][0]["fetch_source"] == 4, ram
        assert ram["observed_successor"]["d0"] & 0xFFFF == 0x1234, ram
        proof.update(
            branch=branch, ram=ram, forged_word_rejected=forge(cli, path, work)
        )
    else:
        branch = read(0x206, 1)
        b = branch["instruction"]
        decision = b["typed"]["conditional_branch"]
        assert b["typed"]["encoded_hex"] == "6606", b
        assert decision["taken"] == (b["sr"] & 4 == 0), b
        assert branch["observed_successor"]["pc"] == (
            0x20E if decision["taken"] else 0x208
        ), branch
        proof["branch"] = branch
    return proof


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--repo", type=Path, default=BASE["SUPPORT"]["ROOT"])
    p.add_argument("--binary", type=Path)
    p.add_argument(
        "--retail", type=Path, help="optional original Madou Monogatari I cartridge"
    )
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output.mkdir(exist_ok=False, parents=True)
    for name in ["generated", "retail"] if args.retail else ["generated"]:
        with tempfile.TemporaryDirectory(dir=args.output) as tmp:
            root = Path(tmp)
            rom = args.retail if name == "retail" else root / "md-stream.md"
            if name == "generated":
                generated(rom)
            proof = run(args, rom, root, name == "generated")
            (args.output / (name + ".json")).write_text(
                json.dumps(proof, indent=2) + "\n"
            )
