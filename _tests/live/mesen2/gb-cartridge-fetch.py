#!/usr/bin/env python3
"""Check a managed SM83 recording against two physical banks at the same bus address."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


# (write address, value, physical ROMX bank) for each CALL $4000.
CASES = {
    "mbc1": (0x01, 4, [(0x2000, 1, 1), (0x2000, 2, 2)]),
    "mbc1m": (0x01, 64, [(0x4000, 0, None), (0x2000, 2, 2), (0x4000, 1, 18)]),
    "mbc3": (0x11, 128, [(0x2000, 127, 127), (0x2000, 0, 1)]),
    "mbc5": (0x19, 512, [(0x3000, 0, None), (0x2000, 2, 2), (0x3000, 1, 258)]),
    "mbc2": (0x05, 16, [(0x2100, 0x1F, 15), (0x2000, 2, 15), (0x2100, 0, 1)]),
    "mbc7": (0x22, 128, [(0x2000, 0x80, 0), (0x2000, 0xFF, 127)]),
}


def cartridge(header, path, mapper="mbc1", dma=False):
    cart_type, count, steps = CASES[mapper]
    rom = bytearray(0x4000 * count)
    rom[0x100:0x104] = bytes.fromhex("00c35001")
    rom[0x104:0x134] = header.read_bytes()[0x104:0x134]
    if mapper == "mbc1m":
        rom[0x40104:0x40134] = rom[0x104:0x134]
    rom[0x134:0x13C] = b"SM83TEST"
    rom[0x143] = 0x80 if path.suffix == ".gbc" else 0
    rom[0x147:0x14A] = bytes([cart_type, count.bit_length() - 2, 0])
    rom[0x40] = 0xD9  # RETI
    # Clear IF, enable VBlank, HALT. On wake, call two different physical banks.
    init = bytes.fromhex("f3 af e00f 3e01 eaffff fb 00")
    work = bytearray([0x76])
    for address, word, bank in steps:
        work += bytes([0x3E, word, 0xEA]) + address.to_bytes(2, "little")
        if bank is not None:
            work += bytes.fromhex("cd0040")
    banks = sorted({bank for _, _, bank in steps if bank is not None})
    if dma:
        # Run the first DMA from HRAM; its source never supplies instruction bytes.
        routine = bytes.fromhex("3e31 e046 0636 05 20fd c9")
        init = (
            bytes.fromhex("210005 1180ff")
            + bytes([6, len(routine)])
            + bytes.fromhex("2a 12 13 05 20fa")
            + init
        )
        rom[0x500 : 0x500 + len(routine)] = routine
        rom[0x3100:0x31A0] = bytes([0x4D]) * 160
        # During the second DMA, ROM fetch requests instead service the DMA source.
        rom[0x300:0x304] = bytes.fromhex("3e30e046")
        rom[0x3D0] = 0xC9
        rom[0x3000:0x30A0] = bytes([0x3C]) * 160
        work += bytes.fromhex("cd80ff fa00fe ea10c0 cd0003")
    code = init + work + bytes([0x18, (-len(work) - 2) & 255])
    rom[0x150 : 0x150 + len(code)] = code
    for bank, code in zip(banks, ["06a1c9", "0eb2c9"]):
        rom[bank * 0x4000 : bank * 0x4000 + 3] = bytes.fromhex(code)
    rom[0x14D] = (-sum(rom[0x134:0x14D]) - 25) & 255
    rom[0x14E:0x150] = (sum(rom) & 65535).to_bytes(2, "big")
    path.write_bytes(rom)


def forge_native_stream(out, ref, image, change):
    """Keep transport and producer-reported event accounting self-consistent after editing one row."""
    source = Path(ref["bundle_path"])
    dest = out / change / source.name
    shutil.copytree(source, dest)
    manifest_path = dest / "manifest.json"
    m = json.loads(manifest_path.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    stream = dest / member["path"]
    events = list(map(json.loads, stream.read_bytes().splitlines()))
    indices = [i for i, e in enumerate(events) if e["class"] == "gb_cartridge_fetch"]
    if change == "missing-fetch":
        events.pop(indices[len(indices) // 2])
        m["counters"]["events"] -= 1
        next(
            f for f in m["terminal"]["event_classes"] if f["id"] == "gb_cartridge_fetch"
        )["observed"] -= 1
    else:
        for i in indices:
            row = events[i]["payload"]
            original = row["content_offset"]
            other = next(
                (
                    offset
                    for offset in range(original % 0x4000, len(image), 0x4000)
                    if original != offset and image[offset] == row["value"]
                ),
                None,
            )
            if other is not None:
                row["content_offset"] = other
                break
        else:
            raise AssertionError("fixture lacks duplicated bank bytes")
    lines = []
    for i, e in enumerate(events):
        e["sequence"] = i
        lines.append(json.dumps(e, separators=(",", ":")).encode() + b"\n")
    data = b"".join(lines)
    stream.write_bytes(data)
    m["counters"]["bytes"] = member["bytes"] = len(data)
    member["records"] = len(events)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    raw = json.dumps(m, separators=(",", ":")).encode()
    manifest_path.write_bytes(raw)
    return {
        "bundle_path": str(dest),
        "manifest_sha256": hashlib.sha256(raw).hexdigest(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=["gb", "gbc"], required=True)
    parser.add_argument("--mapper", choices=CASES, default="mbc1")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--header", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--native", type=Path)
    parser.add_argument("--native-fences", action="store_true")
    parser.add_argument(
        "--dma",
        action="store_true",
        help="exercise HRAM and ROM execution during OAM DMA",
    )
    parser.add_argument(
        "--boot-overlay",
        action="store_true",
        help="verify the built-in boot ROM during the second native frame",
    )
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / ("probe." + args.system)
    cartridge(args.header, rom, args.mapper, args.dma)
    visits = [bank for _, _, bank in CASES[args.mapper][2] if bank is not None]
    banks = sorted(set(visits))
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if args.native:
        env["MESEN_BIN"] = str(args.native.resolve())
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen(args.system, rom)
        status = w.call("status")
        classes = [
            "frame_boundary",
            "gb_sm83_dispatch",
            "mesen_instruction_counter_fence",
            "frame_completed",
        ]

        def record(selected, error=False, origin="next_frame_boundary", **options):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=1,
                        event_classes=selected,
                        output_root=str(out),
                        **options,
                    ),
                ),
                error=error,
            )

        if args.boot_overlay:
            initial = record(classes, origin="launch_first_instruction")
            assert initial["integrity"] == "complete"
            scope = json.loads(
                (Path(initial["bundle_path"]) / "manifest.json").read_bytes()
            )["scope"]
            assert (scope["origin"], scope["f_start"], scope["f_end"]) == (
                "launch_first_instruction",
                0,
                1,
            )
        else:
            w.call(
                "set_breakpoint",
                dict(
                    kind="exec",
                    memory_type="gameboyMemory",
                    start=0x150,
                    end=0x150,
                    pause_on_hit=True,
                ),
            )
            w.call("step", dict(unit="frames", count=500))
            assert any(e.get("pc") == 0x150 for e in w.call("poll_events")["events"])
            w.call("clear_all_breakpoints")
            w.call("resume")
            assert record(classes)["integrity"] == "complete"
        classes.append("gb_cartridge_fetch")
        if args.native_fences:
            classes.append("gb_cartridge_fetch_fence")
        ref = record(classes)
        assert ref["integrity"] == "complete", ref

        def lookup(addr, source, archive=ref):
            return subprocess.run(
                [
                    args.bin / "emucap",
                    "lookup-gb-prg-fetch",
                    *(["--require-native-fences"] if args.native_fences else []),
                    archive["bundle_path"],
                    "--manifest-sha256",
                    archive["manifest_sha256"],
                    "--rom",
                    source,
                    "--address",
                    hex(addr),
                ],
                capture_output=True,
                text=True,
            )

        if args.boot_overlay:
            result = lookup(0, rom)
            assert result.returncode == 0, result.stderr
            receipt = json.loads(result.stdout)
            assert (
                receipt["instruction_records"] > 0
                and receipt["verified_opcode_fetches"] == 0
                and receipt["verified_operand_fetches"] == 0
            ), receipt
            image = rom.read_bytes()
            boot_pcs = set()
            member = Path(ref["bundle_path"]) / "events/segment-000.ndjson"
            for line in member.open():
                event = json.loads(line)
                if event["class"] == "gb_sm83_dispatch":
                    row = event["payload"]
                    pc = row["pc"]
                    assert pc < 0x100 or args.system == "gbc" and 0x200 <= pc < 0x900
                    if row["opcode_prefix"] != image[pc]:
                        boot_pcs.add(pc)
            assert boot_pcs, (
                "expected boot ROM fetches distinguishable from the cartridge bytes"
            )
            (out / "result.json").write_text(
                json.dumps(
                    dict(
                        system=args.system,
                        initial=initial,
                        ref=ref,
                        receipt=receipt,
                        boot_pcs_different_from_raw=sorted(boot_pcs),
                    ),
                    indent=2,
                )
            )
            return
        dma_observation = None
        if args.dma:
            member = Path(ref["bundle_path"]) / "events/segment-000.ndjson"
            redirected = []
            hram_dispatches = 0
            for e in map(json.loads, member.open()):
                row = e["payload"]
                if e["class"] == "gb_sm83_dispatch":
                    pc = row["pc"]
                    hram_dispatches += int(0xFF80 <= pc < 0xFF90)
                if e["class"] == "gb_cartridge_fetch":
                    addr = row["bus_address"]
                    assert not 0x3100 <= addr < 0x31A0, row
                    if 0x3000 <= addr < 0x30A0:
                        assert (
                            0x300 <= pc <= 0x3D0
                            and row["content_offset"] == addr
                            and row["value"] == 0x3C
                        ), (pc, row)
                        redirected.append(addr)

            def read(kind, addr, size):
                return bytes.fromhex(
                    w.call(
                        "read_memory", dict(memory_type=kind, address=addr, length=size)
                    )["hex"]
                )

            assert read("gameboyMemory", 0xC010, 1) == bytes([0x4D])
            assert read("gbSpriteRam", 0, 160) == bytes([0x3C]) * 160
            assert hram_dispatches and redirected
            dma_observation = dict(
                hram_dispatches=hram_dispatches,
                redirected_reads=len(redirected),
                redirected_first=redirected[0],
                redirected_last=redirected[-1],
                first_dma_marker=0x4D,
                second_dma_oam_bytes=160,
            )
        receipts = []
        for addr, offsets, values, operand in [
            (0x4000, [bank * 0x4000 for bank in banks], [6, 14], False),
            (0x4001, [bank * 0x4000 + 1 for bank in banks], [0xA1, 0xB2], True),
        ]:
            result = lookup(addr, rom)
            assert result.returncode == 0, result.stderr
            receipt = json.loads(result.stdout)
            assert [
                (v["file_offset"], v["bank"], v["value"], v["operand"])
                for v in receipt["locations"]
            ] == [
                (off, off // 0x4000, value, operand)
                for off, value in zip(offsets, values)
            ], receipt
            assert [v["occurrences"] for v in receipt["locations"]] == [
                visits.count(bank) for bank in banks
            ], receipt
            receipts.append(receipt)
        forge = importlib.import_module("snes-poll-recording").change_poll_counter
        for field in ["value", "content_offset", "cpu_boundary_count", "epoch"]:
            changed = forge(out, ref, field, ("gb_cartridge_fetch",), xor_mask=1)
            manifest = Path(changed["bundle_path"]) / "manifest.json"
            forged = json.loads(manifest.read_bytes())
            forged["counters"]["bytes"] = next(
                m["bytes"] for m in forged["members"] if m["role"] == "events"
            )
            raw = json.dumps(forged, separators=(",", ":")).encode()
            manifest.write_bytes(raw)
            changed["manifest_sha256"] = hashlib.sha256(raw).hexdigest()
            rejected = lookup(0x4000, rom, changed)
            assert rejected.returncode and "GB fetch at event" in rejected.stderr, (
                field,
                rejected.stderr,
            )
        original = rom.read_bytes()
        native_rejections = {}
        if args.native_fences:
            for name, reason in [
                ("missing-fetch", "native GB fetch counts"),
                ("duplicated-bank-byte", "native GB serviced fetch stream SHA-256"),
            ]:
                forged_ref = forge_native_stream(out, ref, original, name)
                generic = subprocess.run(
                    [
                        args.bin / "emucap",
                        "verify-instruction-trace",
                        forged_ref["bundle_path"],
                        "--manifest-sha256",
                        forged_ref["manifest_sha256"],
                    ],
                    capture_output=True,
                    text=True,
                )
                assert generic.returncode == 0, generic.stderr
                rejected = lookup(0x4000, rom, forged_ref)
                assert rejected.returncode and reason in rejected.stderr, (
                    name,
                    rejected.stderr,
                )
                native_rejections[name] = rejected.stderr.strip()

        altered = bytearray(original)
        altered[-1] ^= 1  # A byte outside the executed or selected bank.
        other = out / ("modified." + args.system)
        other.write_bytes(altered)
        assert lookup(0x4000, other).returncode
        rom.write_bytes(altered)
        try:
            failure = record(classes, error=True)
        finally:
            rom.write_bytes(original)
        assert "differ" in str(failure), failure
        recovery = None
        if args.native_fences:
            over = record(classes, limits={"max_events": 8})
            manifest = json.loads(
                (Path(over["bundle_path"]) / "manifest.json").read_bytes()
            )
            assert (
                over["integrity"] != "complete"
                and manifest["cleanup"]["hooks"] == "released"
            )
            assert lookup(0, rom, over).returncode != 0
            # An overflow can park inside the frame. Reacquire a frame boundary.
            w.call("resume")
            assert record(classes[:-2])["integrity"] == "complete"
            recovered = record(classes)
            assert lookup(0, rom, recovered).returncode == 0
            recovery = dict(limited=over, recovered=recovered)
        (out / "result.json").write_text(
            json.dumps(
                dict(
                    system=args.system,
                    recovery=recovery,
                    mapper=args.mapper,
                    ref=ref,
                    receipts=receipts,
                    original_sha256=receipts[0]["media_sha256"],
                    modified_sha256=hashlib.sha256(altered).hexdigest(),
                    source_changed_rejection=failure,
                    native_rejections=native_rejections,
                    dma=dma_observation,
                ),
                indent=2,
            )
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
