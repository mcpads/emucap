#!/usr/bin/env python3
"""Execute a PI-copied R4300 routine, change its first word, and execute it again."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import shutil
import sys
from cartridge_fetch import LANES
from external_save import session
from joybus_recording import CPU, ROOT, address, bytes_for, crc, imm, rom

COPY = "n64_pi_rom_dma"
FENCE = "n64_pi_rom_dma_fence"
SOURCE = 0x94000
DEST = 0x3F6000
ORIGINAL = 0x240E1234
MODIFIED = 0x240E5678


def fixture(template, path, fmt, tail_copies=1):
    rom(template, path)
    data = bytearray(path.read_bytes())
    code = [imm(9, 29, 29, -64)] + [imm(63, r, 29, 8 * (r - 8)) for r in range(8, 16)]
    code += address(8, 0xA4600000) + address(9, DEST) + address(10, 0x10000000 + SOURCE)
    code += [imm(43, 9, 8, 0), imm(43, 10, 8, 4), imm(9, 12, 0, 79), imm(43, 12, 8, 12)]
    code += address(13, 0xA0000000 + DEST)
    jalr = (13 << 21) | (15 << 11) | 9
    code += [jalr, 0, imm(43, 14, 13, 0x100)]
    code += address(12, MODIFIED) + [
        imm(43, 12, 13, 0),
        jalr,
        0,
        imm(43, 14, 13, 0x104),
    ]
    # The last four cartridge bytes are backed. The remaining 12 bytes are zero-filled by PI.
    code += (
        address(9, DEST + 0x200)
        + address(10, 0x10000000 + len(data) - 4)
        + [imm(9, 11, 0, tail_copies)]
    )
    wait = len(code)
    code += [imm(35, 12, 8, 16), imm(12, 12, 12, 3), imm(5, 12, 0, -3), 0]
    code += [
        imm(43, 9, 8, 0),
        imm(43, 10, 8, 4),
        imm(9, 12, 0, 15),
        imm(43, 12, 8, 12),
        imm(9, 11, 11, -1),
    ]
    code += [imm(5, 11, 0, wait - len(code) - 1), 0]
    code += [imm(55, r, 29, 8 * (r - 8)) for r in range(8, 16)]
    code += [imm(9, 29, 29, 64), 0x8FBF0014, 0x03E00008, 0x27BD0018]
    stub = bytes_for(code)
    data[0x91000 : 0x91000 + len(stub)] = stub
    assert not any(data[SOURCE : SOURCE + 80])
    data[SOURCE : SOURCE + 80] = bytes_for(
        [ORIGINAL, 15 << 21 | 8, 0] + [0xFFFFFFFF - i for i in range(17)]
    )
    data[-4:] = bytes.fromhex("1234fedc")
    data[16:24] = crc(data)
    raw = bytearray(len(data))
    for lane, where in enumerate(LANES[fmt]):
        raw[where::4] = data[lane::4]
    path.write_bytes(raw)


def alter_copy_sample(out, ref, both):
    source = Path(ref["bundle_path"])
    forged = (
        out / ("forged-both-samples" if both else "forged-rdram-sample") / source.name
    )
    shutil.copytree(source, forged)
    manifest = forged / "manifest.json"
    data = json.loads(manifest.read_bytes())
    member = next(m for m in data["members"] if m["role"] == "events")
    path = forged / member["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        e = json.loads(line)
        if e["class"] == COPY and e["payload"]["rdram_address"] == DEST:
            sample = bytearray.fromhex(e["payload"]["rdram_prefix"])
            sample[0] ^= 1
            e["payload"]["rdram_prefix"] = sample.hex()
            if both:
                e["payload"]["rom_prefix"] = sample.hex()
            lines[i] = (json.dumps(e, separators=(",", ":")) + "\n").encode()
            break
    else:
        raise AssertionError("PI transfer sample missing")
    content = b"".join(lines)
    path.write_bytes(content)
    member.update(bytes=len(content), sha256=hashlib.sha256(content).hexdigest())
    raw = json.dumps(data, separators=(",", ":")).encode()
    manifest.write_bytes(raw)
    return dict(
        bundle_path=str(forged), manifest_sha256=hashlib.sha256(raw).hexdigest()
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--native", type=Path)
    p.add_argument("--template", type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--format", choices=LANES, default="z64")
    args = p.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True)
    args.rom = args.output / ("pi-dma." + args.format)
    fixture(args.template, args.rom, args.format)
    cli = args.bin / "emucap"

    def lookup(ref, addr, media=None):
        return subprocess.run(
            [
                cli,
                "lookup-n64-pi-dma-fetch",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--rom",
                media or args.rom,
                "--rdram-address",
                hex(addr),
            ],
            capture_output=True,
            text=True,
        )

    summaries = []
    for name, parts in [("split", [1, 1]), ("whole", [2])]:
        with session(args, name) as (w, record, out):
            saved = args.output / "same.state"
            if name == "split":
                w.call("save_state", dict(path=str(saved)))
            w.call(
                "load_state",
                dict(
                    path=str(saved),
                    expected_sha256=hashlib.sha256(saved.read_bytes()).hexdigest(),
                ),
            )
            cap = w.call("status")["recording_capability"]
            assert {COPY, FENCE} <= {c["id"] for c in cap["event_classes"]}
            record(classes=CPU + [COPY], error=True)
            refs = [
                record(frames=frames, classes=CPU + [COPY, FENCE]) for frames in parts
            ]
            assert all(r["integrity"] == "complete" for r in refs), refs
            results = []
            trace = []
            for ref in refs:
                proof = lookup(ref, DEST)
                assert proof.returncode == 0, proof.stderr
                r = json.loads(proof.stdout)
                results.append(r)
                assert r["closing_count"] - r["opening_count"] == 2 * len(
                    r["copies_covering_word"]
                )
                assert r["verified_prefix_bytes"] == 68 * len(r["copies_covering_word"])
                clipped = lookup(ref, DEST + 0x200)
                assert clipped.returncode == 0, clipped.stderr
                for cut in json.loads(clipped.stdout)["copies_covering_word"]:
                    assert (
                        cut["length"],
                        cut["backed_length"],
                        cut["copied_word"],
                        cut["first_fetch"],
                    ) == (16, 4, 0x1234FEDC, None)
                for copy in r["copies_covering_word"]:
                    assert (
                        copy["rom_offset"],
                        copy["cart_address"],
                        copy["length"],
                        copy["backed_length"],
                        copy["copied_word"],
                    ) == (SOURCE, 0x10000000 + SOURCE, 80, 80, ORIGINAL)
                    assert copy["file_byte_offsets"] == [
                        SOURCE + i for i in LANES[args.format]
                    ]
                    assert copy["equal_fetches"] == copy["different_fetches"] == 1
                    first = copy["first_fetch"]
                    changed = copy["first_different_fetch"]
                    assert (
                        first["pc"] == 0xA0000000 + DEST
                        and first["opcode"] == ORIGINAL
                        and changed["opcode"] == MODIFIED
                    )
                    assert (
                        copy["next_dispatch_ordinal"]
                        <= first["ordinal"]
                        < changed["ordinal"]
                    )
                    trace.append(copy)
                tail = lookup(ref, DEST + 64)
                assert (
                    tail.returncode == 0
                    and not json.loads(tail.stdout)["copies_covering_word"]
                ), tail.stderr
            ram = bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="rdram", address=DEST + 0x100, length=8),
                )["hex"]
            )
            assert ram == bytes.fromhex("0000123400005678"), ram.hex()
            padding = w.call(
                "read_memory",
                dict(memory_type="rdram", address=DEST + 0x200, length=16),
            )["hex"]
            assert padding == "1234fedc" + "00" * 12, padding
            assert len(trace) == 2
            if name == "split":
                media = out / "different.z64"
                raw = bytearray(args.rom.read_bytes())
                raw[-1] ^= 1
                media.write_bytes(raw)
                assert lookup(refs[0], DEST, media).returncode
                sys.path.insert(0, str(ROOT / "_tests/live/mesen2"))
                forge = importlib.import_module(
                    "snes-poll-recording"
                ).change_poll_counter
                for both, message in [
                    (False, "source or destination bytes differ"),
                    (True, "source differs from raw cartridge"),
                ]:
                    bad = lookup(alter_copy_sample(out, refs[0], both), DEST)
                    assert bad.returncode and message in bad.stderr, bad.stderr
                for key in ["sequence", "next_dispatch_ordinal", "rom_offset"]:
                    bad = lookup(forge(out, refs[0], key, (COPY,)), DEST)
                    assert bad.returncode, bad.stdout
            summaries.append(
                dict(windows=results, trace=trace, guest_results=ram.hex())
            )
    assert summaries[0]["trace"] == summaries[1]["trace"]
    assert (
        summaries[0]["windows"][0]["closing_count"]
        == summaries[0]["windows"][1]["opening_count"]
    )
    if args.format == "z64":
        args.rom = args.output / "overflow.z64"
        fixture(args.template, args.rom, "z64", 129)
        with session(args, "overflow") as (_, record, out):
            lost = record(frames=1, classes=CPU + [COPY, FENCE])
            assert lost["integrity"] != "complete" and lookup(lost, DEST).returncode
            manifest = json.loads(
                (Path(lost["bundle_path"]) / "manifest.json").read_bytes()
            )
            assert "native PI DMA history overwritten" in manifest["terminal"]["reason"]
            (out / "loss.json").write_text(json.dumps(manifest["terminal"], indent=2))
    (args.output / "summary.json").write_text(json.dumps(summaries, indent=2))


if __name__ == "__main__":
    main()
