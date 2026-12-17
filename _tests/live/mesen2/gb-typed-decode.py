#!/usr/bin/env python3
"""Qualify strict typed SM83 decoding with raw serviced fetches on GB/GBC."""

import argparse
import hashlib
import shutil
import json
import os
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

support = runpy.run_path(str(Path(__file__).with_name("gb-cartridge-fetch.py")))
CPU = [
    "frame_boundary",
    "gb_sm83_dispatch",
    "mesen_instruction_counter_fence",
    "frame_completed",
]
FETCH = CPU + ["gb_cartridge_fetch", "gb_cartridge_fetch_fence"]


def generate(stock, path):
    support["cartridge"](stock, path)
    image = bytearray(path.read_bytes())
    # MBC1 ROMX bank 1 executes CB 11. Bank 2 sets IE/IF with IME clear.
    # Its HALT bug makes LD A,d8 read its own opcode twice, then execute the NOP.
    image[0x4000:0x4003] = bytes.fromhex("cb11c9")
    code = bytes.fromhex("f3 3e01 e00f 76 3e 00 76 18")
    image[0x8000 : 0x8000 + len(code)] = code
    # HALT-bug JR consumes $18 as displacement. The following HALT-bug CALL
    # consumes its own $CD as the low immediate, links to $4025 and reaches $40CD.
    image[0x8022:0x802B] = bytes.fromhex("76 cd 40 af e00f fb 00 c9")
    image[0x80CD] = 0xC9
    image[0x14E:0x150] = bytes(2)
    image[0x14E:0x150] = (sum(image) & 65535).to_bytes(2, "big")
    path.write_bytes(image)


def capture(args, root, media, generated):
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo.resolve()),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
    )
    w = Witness(root, env, args.mcp.resolve())
    try:
        w.process.initialize()
        w.call("bootstrap")
        system = media.suffix[1:].lower()
        launch = w.launch_frozen(system, media)
        try:
            revision = w.call("status")["capability_revision"]

            def record(classes):
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=revision,
                        arguments=dict(
                            origin="next_frame_boundary",
                            frames=1,
                            event_classes=classes,
                            output_root=str(root),
                        ),
                    ),
                )
                assert ref["integrity"] == "complete", ref
                return ref

            pc = 0x150 if generated else 0x100
            w.call(
                "set_breakpoint",
                dict(
                    kind="exec",
                    memory_type="gameboyMemory",
                    start=pc,
                    end=pc,
                    pause_on_hit=True,
                ),
            )
            w.call("step", dict(unit="frames", count=500))
            assert any(e.get("pc") == pc for e in w.call("poll_events")["events"])
            w.call("clear_all_breakpoints")
            w.call("resume")
            record(CPU)
            return record(FETCH)
        finally:
            w.call("stop", dict(launch_id=launch["launch_id"]))
    finally:
        w.process.close()


def forge_decode(root, ref, change):
    src = Path(ref["bundle_path"])
    dst = root / change / src.name
    shutil.copytree(src, dst)
    manifest_path = dst / "manifest.json"
    m = json.loads(manifest_path.read_bytes())
    member = next(row for row in m["members"] if row["role"] == "events")
    stream = dst / member["path"]
    events = [json.loads(line) for line in stream.read_bytes().splitlines()]
    if change == "wrong-halt":
        row = next(
            e
            for e in events
            if e["class"] == "gb_sm83_dispatch" and e["payload"]["halt_bug"]
        )
        row["payload"]["halt_bug"] = False
    else:
        # Remove the actual CB selector even though its byte is present in the bound ROM.
        row = next(
            e
            for e in events
            if e["class"] == "gb_cartridge_fetch"
            and e["payload"]["content_offset"] == 0x4001
            and e["payload"]["operand"]
        )
        events.remove(row)
        next(
            c for c in m["terminal"]["event_classes"] if c["id"] == "gb_cartridge_fetch"
        )["observed"] -= 1
        m["counters"]["events"] = member["records"] = len(events)
        digest = hashlib.sha256()
        for event in events:
            row = event["payload"]
            if event["class"] == "gb_cartridge_fetch":
                digest.update(
                    struct.pack(
                        "<QHIBB",
                        event["clock"]["tick"],
                        row["bus_address"],
                        row["content_offset"],
                        row["value"],
                        row["operand"],
                    )
                )
            elif event["class"] == "gb_cartridge_fetch_fence" and row["closing"]:
                row["native_fetch_sha256"] = digest.hexdigest()
                row["operands"] -= 1
    for i, event in enumerate(events):
        event["sequence"] = i
    data = b"".join(
        json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
    )
    stream.write_bytes(data)
    m["counters"]["bytes"] = member["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    data = json.dumps(m, separators=(",", ":")).encode()
    manifest_path.write_bytes(data)
    return {
        "bundle_path": str(dst),
        "manifest_sha256": hashlib.sha256(data).hexdigest(),
    }


def verify(args, root, media, ref, generated):
    def check(source=ref, image=media, ordinal=None, rejected=None):
        cmd = [
            args.cli,
            "verify-gb-cartridge-decode",
            source["bundle_path"],
            "--manifest-sha256",
            source["manifest_sha256"],
            "--rom",
            image,
        ]
        if ordinal is not None:
            cmd += ["--ordinal", str(ordinal)]
        out = subprocess.run(cmd, capture_output=True, text=True)
        if rejected:
            assert out.returncode and rejected in out.stderr, out.stderr
            return rejected
        assert not out.returncode, out.stderr
        return json.loads(out.stdout)

    result = check()
    assert result["instruction_records"] > 0
    if generated:
        assert result["cb_instructions"] and result["halt_bug_dispatches"]
        directory = Path(ref["bundle_path"])
        manifest = json.loads((directory / "manifest.json").read_bytes())
        stream = next(m["path"] for m in manifest["members"] if m["role"] == "events")
        rows = [
            e["payload"]
            for line in (directory / stream).read_bytes().splitlines()
            if (e := json.loads(line))["class"] == "gb_sm83_dispatch"
        ]
        controls = []
        for pc, opcode, offsets, values in [
            (0x4000, 0xCB, [0x4000, 0x4001], [0xCB, 0x11]),
            (0x4000, 0xF3, [0x8000], [0xF3]),
            (0x4006, 0x3E, [0x8006, 0x8006], [0x3E, 0x3E]),
        ]:
            row = next(
                e for e in rows if e["pc"] == pc and e["opcode_prefix"] == opcode
            )
            decoded = check(ordinal=row["ordinal"])["selected"]
            assert decoded["file_offsets"] == offsets and decoded["bytes"] == values, (
                decoded
            )
            assert decoded["halt_bug"] == (pc == 0x4006)
            controls.append(decoded)
        for pc, opcode, field, next_pc, bug in (
            (0x0161, 0xCD, "direct_target_pc", 0x4000, False),
            (0x016C, 0x18, "direct_target_pc", 0x015B, False),
            (0x4006, 0x3E, "fallthrough_pc", 0x4007, True),
            (0x4009, 0x18, "direct_target_pc", 0x4022, True),
            (0x4023, 0xCD, "direct_target_pc", 0x40CD, True),
        ):
            i = next(
                i
                for i, r in enumerate(rows)
                if r["pc"] == pc and r["opcode_prefix"] == opcode
            )
            selected = check(ordinal=rows[i]["ordinal"])["selected"]
            flow = selected["static_control"]
            assert (
                flow[field] == rows[i + 1]["pc"] == next_pc
                and selected["halt_bug"] == bug
            ), selected
            assert (
                flow["sequential_cursor"]
                == (pc + len(selected["bytes"]) - int(bug)) & 0xFFFF
            )
            if bug and opcode in (0x18, 0xCD):
                assert selected["file_offsets"][:2] == [pc + 0x4000] * 2
                assert selected["bytes"][:2] == [opcode, opcode]
            if opcode == 0xCD:
                after = next(
                    j
                    for j in range(i + 1, len(rows))
                    if rows[j]["opcode_prefix"] == 0xC9
                )
                assert (
                    flow["return_site_pc"] == rows[after + 1]["pc"] == pc + 3 - int(bug)
                ), selected
            controls.append(selected)
        result["selected_controls"] = controls
        wrong = root / "wrong.gb"
        data = media.read_bytes()
        wrong.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        result["wrong_media"] = check(
            image=wrong, rejected="raw cartridge bytes or SHA-256 differ"
        )
        forged = support["forge_native_stream"](root, ref, data, "wrong-bank")
        result["wrong_bank"] = check(
            source=forged, rejected="native GB serviced fetch stream SHA-256 differs"
        )
        result["false_halt_state"] = check(
            source=forge_decode(root, ref, "wrong-halt"),
            rejected="serviced SM83 fetch disagrees with dispatch",
        )
        result["missing_cb_selector"] = check(
            source=forge_decode(root, ref, "missing-cb"),
            rejected="incomplete or illegal serviced SM83 encoding",
        )
        result["outside_window"] = check(
            ordinal=result["instruction_records"],
            rejected="selected ordinal outside SM83 field",
        )
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "--stock",
        type=Path,
        required=True,
        help="Caller-owned raw .gb or .gbc cartridge",
    )
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = p.parse_args()
    results = {}
    with tempfile.TemporaryDirectory(prefix="emucap-sm83-") as tmp:
        for system in ("gb", "gbc", "stock"):
            root = Path(tmp) / system
            root.mkdir()
            media = (
                args.stock.resolve()
                if system == "stock"
                else root / ("probe." + system)
            )
            if system != "stock":
                generate(args.stock, media)
            ref = capture(args, root, media, system != "stock")
            results[system] = verify(args, root, media, ref, system != "stock")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
