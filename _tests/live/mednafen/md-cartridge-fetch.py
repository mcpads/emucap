#!/usr/bin/env python3
"""Verify actual 68000 fetch origins on raw ROMs, SSF2 banks and WRAM aliases."""
import argparse
import json
import runpy
import shutil
import tempfile
import socket
import struct
import subprocess
from pathlib import Path

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

SUPPORT = runpy.run_path(str(Path(__file__).with_name("md-instruction-recording.py")))
CLASSES = [
    "frame_boundary",
    "md_cartridge_instruction_fence",
    "md_cartridge_instruction",
    "frame_completed",
]


def fixture(path, mapper):
    SUPPORT["fixture"](path)
    image = bytearray(path.read_bytes())

    def put(offset, code):
        raw = bytes.fromhex(code)
        image[offset : offset + len(raw)] = raw

    if mapper == "ssf2":
        image.extend(bytes(0x380000 - len(image)))
        image[0x182:0x18E] = b"T-12056 -00 "
        struct.pack_into(">I", image, 0x1A4, len(image) - 1)
        code = "".join(
            f"13fc 000{bank} 00a1 30f3 4eb9 0008 0000 " for bank in (4, 5, 6)
        )
        put(0x200, code + "4e72 2700")
        for bank, opcode in [(4, "7001"), (5, "7001"), (6, "7002")]:
            put(bank << 19, opcode + " 4e75")
    elif mapper == "sram":
        image[0x1B0:0x1BC] = struct.pack(">III", 0x5241F820, 0x200000, 0x203FFF)
        put(0x200, "23fc 7003 4e75 0020 0000 4eb9 0020 0000 4e72 2700")
    elif mapper == "eeprom":
        image[0x1B0:0x1B4] = bytes.fromhex("5241e840")
        put(0x200, "4e71 4e72 2700")
    else:
        put(
            0x200,
            "23fc 4e71 4e75 00ff 0100 4eb9 00e0 0100 4eb9 00ff 0100 "
            "23fc 7003 4e75 00ff 0100 4eb9 00e0 0100 4eb9 0100 0400 4e72 2700",
        )
        put(0x400, "4e71 4e75")
    checksum = sum(w for (w,) in struct.iter_unpack(">H", image[0x200:])) & 0xFFFF
    struct.pack_into(">H", image, 0x18E, checksum)
    path.write_bytes(image)


def reject_resealed_banks(cli, original, folder):
    reasons = {}
    for edit, reason in (
        ("offset", "invalid MD fetch source or address"),
        ("offset_and_selector", "native MD cartridge fetch count or digest differs"),
    ):
        with tempfile.TemporaryDirectory(dir=folder) as temporary:
            dest = Path(temporary) / original.name
            shutil.copytree(original, dest)
            manifest = dest / "manifest.json"
            m = json.loads(manifest.read_bytes())
            (member,) = [x for x in m["members"] if x["role"] == "events"]
            segment = dest / member["path"]
            events = [json.loads(line) for line in segment.read_text().splitlines()]
            forged = next(
                e["payload"]
                for e in events
                if e["class"] == CLASSES[2] and e["payload"]["bank"] == 4
            )
            forged["source_offset"] += 0x80000
            if edit == "offset_and_selector":
                forged["bank"] = 5
            segment.write_text(
                "".join(json.dumps(e, separators=(",", ":")) + "\n" for e in events)
            )
            m["counters"]["bytes"] = member["bytes"] = segment.stat().st_size
            member["sha256"] = file_digest(segment)
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            failed = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    dest,
                    "--manifest-sha256",
                    file_digest(manifest),
                ],
                capture_output=True,
                text=True,
            )
            assert failed.returncode and reason in failed.stderr, failed
            reasons[edit] = failed.stderr.strip()
    return reasons


def capture(repo, binaries, out, rom, binary, classes):
    out.mkdir()
    movie = out / "neutral.movie"
    movie.write_text("0:\n")
    bundles = out / "bundles"
    bundles.mkdir()
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = host_environment(
        binary,
        EMUCAP_REPO_ROOT=str(repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(port),
    )
    mcp = SUPPORT["McpProcess"](binaries / "emucap-mcp", env, out / "mcp.log")
    launch = None
    try:
        mcp.initialize()
        mcp.tool("bootstrap", {})
        launch = mcp.tool(
            "launch",
            dict(
                system="md",
                content_path=str(rom),
                execution_profile="repeatable",
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        verify_launch(launch, binary)
        revision = mcp.tool("status", {})["capability_revision"]
        result = mcp.tool(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=revision,
                arguments=dict(
                    frames=1,
                    origin="reset_release",
                    input_path=str(movie),
                    require_repeatable=True,
                    event_classes=classes,
                    output_root=str(bundles),
                ),
            ),
        )
        assert result["integrity"] == "complete", result
        path = Path(result["bundle_path"])
        verify_bundle_host(path, launch)
    finally:
        try:
            if launch:
                mcp.tool("stop", dict(launch_id=launch["launch_id"]))
        finally:
            mcp.close()

    return path, result, launch


def run(repo, binaries, out, rom, name, binary):
    path, result, launch = capture(repo, binaries, out, rom, binary, CLASSES)

    def lookup(address, media=rom):
        return [
            binaries / "emucap",
            "lookup-md-cartridge-fetch",
            path,
            "--manifest-sha256",
            result["manifest_sha256"],
            "--rom",
            media,
            "--address",
            str(address),
        ]

    pcs = {
        "ssf2": [0x80000],
        "linear": [0x200, 0xE00100, 0xFF0100, 0x400],
        "sram": [0x200, 0x200000],
        "eeprom": [0x200],
    }.get(name, [])
    if not pcs:
        with (path / "events/segment-000.ndjson").open() as f:
            first = next(
                e for line in f if (e := json.loads(line))["class"] == CLASSES[2]
            )
        pcs = [first["payload"]["bus_address"]]
    receipts = {pc: json.loads(subprocess.check_output(lookup(pc))) for pc in pcs}
    locs = receipts[pcs[0]]["locations"]
    resealed = {}
    if name == "ssf2":
        resealed = reject_resealed_banks(binaries / "emucap", path, out)
        assert [(l["bank"], l["file_offset"], l["opcode"]) for l in locs] == [
            (4, 0x200000, 0x7001),
            (5, 0x280000, 0x7001),
            (6, 0x300000, 0x7002),
        ], locs
    elif name == "linear":
        for pc, expected in [(0xE00100, [0x4E71, 0x7003]), (0xFF0100, [0x4E71])]:
            got = receipts[pc]["locations"]
            assert [l["opcode"] for l in got] == expected and all(
                l["source"] == "work_ram"
                and l["ram_offset"] == 0x100
                and l["file_offset"] is None
                for l in got
            ), got
        assert receipts[0x400]["locations"][0]["file_offset"] == 0x400
    elif name == "sram":
        assert locs[0]["source"] == "sram_board_rom"
        assert receipts[0x200000]["locations"][0]["source"] == "sram", receipts
    elif name == "eeprom":
        assert (
            locs[0]["source"] == "unknown"
            and receipts[0x200]["verified_cartridge_fetches"] == 0
        )
    else:
        assert (
            receipts[pcs[0]]["verified_cartridge_fetches"] > 0
            and locs[0]["file_offset"] is not None
        )
    wrong = out / "wrong.md"
    altered = bytearray(rom.read_bytes())
    altered[-1] ^= 1
    wrong.write_bytes(altered)
    negative = subprocess.run(lookup(pcs[0], wrong), capture_output=True, text=True)
    assert (
        negative.returncode
        and "differs from the managed primary content" in negative.stderr
    )
    (out / "result.json").write_text(
        json.dumps(
            dict(
                name=name,
                host=launch["host_build"],
                receipts=receipts,
                wrong_image_rejected=True,
                resealed_rejections=resealed,
            ),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=SUPPORT["ROOT"])
    parser.add_argument("--retail", type=Path)
    parser.add_argument("--binary", type=Path, help="pin a candidate native executable")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    for name in ("linear", "sram", "ssf2", "eeprom"):
        rom = out / (name + ".md")
        fixture(rom, name)
        run(args.repo.resolve(), args.bin.resolve(), out / name, rom, name, args.binary)
    if args.retail:
        run(
            args.repo.resolve(),
            args.bin.resolve(),
            out / "retail",
            args.retail.resolve(),
            "retail",
            args.binary,
        )
