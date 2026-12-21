#!/usr/bin/env python3
"""Exercise CPU mirror, full-bank, WMDATA and DMA writers of a routine fetched from WRAM."""

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
from snes_wram_forgery import check as check_forgery
from support import McpProcess, ROOT

CLASSES = [
    "frame_boundary",
    "snes_wram_bus_block",
    "snes_wram_bus_fence",
    "frame_completed",
]


def fixture(path, hdma=False):
    rom = bytearray(32768)
    code = bytearray([0x78])  # SEI, reset emulation mode
    writers = []

    def write(address, value):
        code.extend((0xA9, value))  # LDA #imm
        pc = 0x8000 + len(code)
        code.extend((0x8D, address & 255, address >> 8))  # STA abs
        return pc

    def call():
        code.extend((0x22, 0, 0x10, 0x7E))  # JSL WRAM

    def pointer():
        for a, v in ((0x2181, 0), (0x2182, 0x10), (0x2183, 0)):
            write(a, v)

    write(0x1001, 0x6B)  # RTL
    writers.append(write(0x1000, 0x1A))  # INC A, through mirror
    call()
    code.extend((0xA9, 0x3A))
    writers.append(0x8000 + len(code))
    code.extend((0x8F, 0, 0x10, 0x7E))  # DEC A, direct bank
    call()
    pointer()
    writers.append(write(0x2180, 0x3A))  # same byte, different real writer
    call()
    pointer()
    for a, v in (
        (0x4300, 0),
        (0x4301, 0x80),
        (0x4302, 0),
        (0x4303, 0x82),
        (0x4304, 0),
        (0x4305, 1),
        (0x4306, 0),
        (0x420B, 1),
    ):
        write(a, v)
    call()
    if hdma:
        pointer()
        for address, value in (
            (0x4310, 0),
            (0x4311, 0x80),
            (0x4312, 0x10),
            (0x4313, 0x82),
            (0x4314, 0),
        ):
            write(address, value)
        code.extend((0xAD, 0x12, 0x42, 0x10, 0xFB))  # wait for VBlank
        write(0x420C, 2)  # select channel 1 for next frame
        code.extend((0xAF, 0, 0x10, 0x7E, 0xC9, 0x1A, 0xD0, 0xF8))
        write(0x420C, 0)
        call()
        code.append(0xDB)  # STP after executing INC A and RTL
        rom[0x210:0x213] = bytes((1, 0x1A, 0))  # one direct HDMA line
    write(0x4200, 0x80)  # NMI once per frame
    code.extend((0xCB, 0x80, 0xFD))  # WAI/BRA
    rom[: len(code)] = code
    rom[0x180:0x185] = bytes([0x22, 0, 0x10, 0x7E, 0x40])  # NMI JSL WRAM; RTI
    rom[0x200] = 0xEA
    rom[0x7FC0:0x7FD5] = b"EMUCAP WRAM LINEAGE  "
    rom[0x7FD5:0x7FDC] = bytes([0x20, 0, 5, 0, 1, 0x33, 0])
    rom[0x7FFA:0x7FFE] = bytes((0x80, 0x81, 0, 0x80))
    checksum = (sum(rom) + 510) & 0xFFFF
    rom[0x7FDC:0x7FE0] = (checksum ^ 0xFFFF).to_bytes(2, "little") + checksum.to_bytes(
        2, "little"
    )
    assert len(rom) == 0x8000
    path.write_bytes(rom)
    return writers


def capture(args, work, whole=False, host_edit=False, legacy=False):
    work.mkdir()
    rom = work / "writer.sfc"
    writers = fixture(rom, args.hdma)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo.resolve()),
        EMUCAP_EMU_HOME=str(work / "home"),
        EMUCAP_PORT=str(port),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    mcp = McpProcess(args.bin / "emucap-mcp", env, work / "mcp.log")
    launch = None
    try:
        mcp.initialize()
        mcp.tool("bootstrap", {})
        launch = mcp.tool(
            "launch",
            dict(
                system="snes",
                content_path=str(rom),
                execution_profile="repeatable",
                start_frozen=True,
                sound=False,
                display=False,
                name="wram-writer",
            ),
        )
        status = mcp.tool("status", {})
        classes = list(CLASSES)
        if not legacy:
            classes[2] = "snes_wram_writer_fence"
        assert set(classes) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }
        proofs = []
        refs = []
        for origin in (
            ("reset_release",) if whole else ("reset_release", "next_frame_boundary")
        ):
            if host_edit and origin == "next_frame_boundary":
                same = mcp.tool(
                    "read_memory",
                    dict(memory_type="snesWorkRam", address=0x1000, length=1),
                )
                mcp.tool(
                    "write_memory",
                    dict(memory_type="snesWorkRam", address=0x1000, hex=same["hex"]),
                )
            result = mcp.tool(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=2 if whole else 1,
                        event_classes=classes,
                        output_root=str(work),
                    ),
                ),
            )
            assert result["integrity"] == "complete", result
            root = Path(result["bundle_path"])
            digest = result["manifest_sha256"]
            refs.append(dict(bundle_path=str(root), manifest_sha256=digest))

            def lookup(addr):
                cmd = [
                    args.bin / "emucap",
                    "lookup-snes-wram-writer",
                    root,
                    "--manifest-sha256",
                    digest,
                    "--address",
                    hex(addr),
                ]
                return json.loads(subprocess.check_output(cmd))

            x = lookup(0x7E1000)
            mirror = lookup(0x001000)
            assert (
                mirror["matches"] == []
                and x["wram_offset"] == mirror["wram_offset"] == 0x1000
            )
            if origin == "reset_release":
                observed = x["matches"]
                assert [r["opcode"] for r in observed[:4]] == [
                    0x1A,
                    0x3A,
                    0x3A,
                    0xEA,
                ], x
                last = [r["last_write"] for r in observed[:4]]
                assert [v["writer_pc"] for v in last] == [*writers, None], last
                assert [v["writer_opcode"] for v in last] == [0x8D, 0x8F, 0x8D, None]
                assert [v["dispatch_in_window"] for v in last] == [
                    True,
                    True,
                    True,
                    None,
                ]
                assert [v["bus_address"] for v in last] == [
                    0x1000,
                    0x7E1000,
                    0x2180,
                    0x2180,
                ]
                assert [v["actor"] for v in last] == ["cpu_instruction"] * 3 + [
                    "dma"
                ] and last[-1]["channel"] == 0
                assert x["matches_without_observed_writer"] == 0
            elif not args.hdma:
                assert (
                    x["matches_without_observed_writer"] > 0
                    and x["matches_with_writer"] == 0
                ), x
            if args.hdma and (whole or origin == "next_frame_boundary"):
                h = x["matches"][-1]
                w = h["last_write"]
                assert (
                    h["opcode"],
                    w["actor"],
                    w["value"],
                    w["channel"],
                    w["bus_address"],
                ) == (0x1A, "hdma", 0x1A, 1, 0x2180), h
                assert w["master_clock"] < h["master_clock"] and w["writer_pc"] is None
            manifest = json.loads((root / "manifest.json").read_bytes())
            proofs.append(
                dict(
                    origin=origin,
                    runtime=manifest["runtime"],
                    lookup=x,
                    forgeries=(
                        check_forgery(
                            args.bin / "emucap", root, 0x7E1000, hdma=args.hdma
                        )
                        if not whole and (origin == "next_frame_boundary") == args.hdma
                        else {}
                    ),
                )
            )
        return proofs, refs
    finally:
        try:
            if launch:
                mcp.tool("stop", {"launch_id": launch["launch_id"]})
        finally:
            mcp.close()


def verify(args, work):
    split, refs = capture(args, work / "split")
    whole_proofs, _ = capture(args, work / "whole", whole=True)
    whole = whole_proofs[0]

    def campaign(entries, reason=None):
        index = work / "campaign.jsonl"
        first = json.loads(
            (Path(refs[0]["bundle_path"]) / "manifest.json").read_text()
        )["scope"]
        header = dict(
            origin="reset_release", f_start=first["f_start"], f_end=first["f_start"] + 2
        )
        index.write_text("".join(json.dumps(row) + "\n" for row in [header, *entries]))
        result = subprocess.run(
            [
                args.bin / "emucap",
                "lookup-snes-wram-writer-campaign",
                index,
                "--address",
                "0x7e1000",
            ],
            capture_output=True,
            text=True,
        )
        if reason:
            assert result.returncode and reason in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    chain = campaign(refs)
    assert (
        chain["campaign"]["windows"] == 2
        and chain["campaign"]["f_end"] - chain["campaign"]["f_start"] == 2
    )
    for key, value in whole["lookup"].items():
        if key != "manifest_sha256":
            assert chain[key] == value, (key, chain[key], value)
    campaign(refs[:1], "incomplete")
    campaign(refs + refs[1:], "origin or frame seam")
    if not args.hdma:
        edited, other = capture(args, work / "edited", host_edit=True)
        assert (
            edited[0]["lookup"]["closing"]["host_write_generation"] + 1
            == edited[1]["lookup"]["opening"]["host_write_generation"]
        )
        campaign(other, "native frame seam")
        campaign([refs[0], other[1]], "campaign launch")
        _, legacy = capture(args, work / "legacy", whole=True, legacy=True)
        campaign(legacy, "host-write generation fence")
    left, right = [s["lookup"] for s in split]
    joined = whole["lookup"]
    assert left["closing"] == right["opening"]
    assert (
        joined["verified_wram_fetches"]
        == left["verified_wram_fetches"] + right["verified_wram_fetches"]
    )
    assert joined["matches_without_observed_writer"] == 0
    assert joined["matches_with_writer"] == left["matches_with_writer"] + len(
        right["matches"]
    )

    def events(x):
        return [
            (r["master_clock"], r["cpu_cycle"], r["opcode"], r["wram_offset"])
            for r in x["matches"]
        ]

    assert events(left) + events(right) == events(joined)
    if args.hdma:
        assert left["matches"] + right["matches"] == joined["matches"]
        assert (left["opening"], right["closing"]) == (
            joined["opening"],
            joined["closing"],
        )
    else:
        assert joined["matches"][-1]["last_write"]["actor"] == "dma"
    return {"split": split, "whole": whole, "campaign": chain}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument(
        "--hdma",
        action="store_true",
        help="exercise a channel-one HDMA rewrite before executing WRAM",
    )
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--scratch", type=Path)
    args = p.parse_args()
    args.bin = args.bin.resolve()
    if args.scratch:
        args.scratch.mkdir(parents=True, exist_ok=False)
        result = verify(args, args.scratch.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="snes-wram-writer-") as t:
            result = verify(args, Path(t))
    args.output.write_text(json.dumps(result, indent=2) + "\n")
