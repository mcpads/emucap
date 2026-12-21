"""Check cold native PRX/PBP loader maps against a generated relocated Allegrex guest."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from dispatch_recording import OP, ROOT, Witness, free_port

FENCE = "psp_allegrex_module_launch_fence"


def run(args, folder, image, member, elf):
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_PSP_BRIDGE_BIN=str(args.bin / "emucap-ppsspp-bridge"),
    )
    env.pop("EMUCAP_PPSSPP_BIN", None)
    if args.native:
        env["EMUCAP_PPSSPP_BIN"] = str(args.native.resolve())
    witness = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        witness.process.initialize()
        launch = witness.call(
            "launch",
            dict(
                system="psp",
                content_path=str(image),
                display=False,
                sound=False,
                execution_profile="repeatable",
                start_frozen=True,
            ),
        )
        status = witness.call("status")
        assert FENCE in {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }, status
        pc = status["launch_start"]["pc"]
        ref = witness.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    origin="launch_first_instruction",
                    frames=1,
                    require_repeatable=True,
                    event_classes=["frame_boundary", OP, FENCE, "frame_completed"],
                    limits=dict(max_host_ms=120000),
                    output_root=str(folder),
                ),
            ),
        )
        assert ref["integrity"] == "complete", ref
    finally:
        try:
            if launch:
                witness.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            witness.process.close()
    root = Path(ref["bundle_path"])
    fences, first = [], None
    for file in sorted((root / "events").glob("*.ndjson")):
        with file.open() as stream:
            for line in stream:
                row = json.loads(line)
                if row["class"] == FENCE:
                    fences.append(row["payload"])
                if row["class"] == OP and first is None:
                    first = row["payload"]
    opening, closing = fences
    keys = (
        "content_sha256",
        "entry_pc",
        "load_bias",
        "content_bytes",
        "elf_offset",
        "elf_bytes",
        "segments_le",
    )
    assert all(opening[k] == closing[k] for k in keys)
    assert opening["content_sha256"] == hashlib.sha256(image.read_bytes()).hexdigest()
    assert (opening["content_bytes"], opening["elf_offset"], opening["elf_bytes"]) == (
        image.stat().st_size,
        member,
        len(elf),
    )
    assert (
        opening["load_bias"]
        and opening["load_bias"] + struct.unpack_from("<I", elf, 24)[0]
        == pc
        == first["pc"]
    )
    phoff = struct.unpack_from("<I", elf, 28)[0]
    phcount = struct.unpack_from("<H", elf, 44)[0]
    expected = []
    for i in range(phcount):
        kind, off, va, _, size, memory = struct.unpack_from("<6I", elf, phoff + 32 * i)
        if kind == 1:
            expected.append((i, opening["load_bias"] + va, off, size, memory))
    assert (
        list(struct.iter_unpack("<5I", bytes.fromhex(opening["segments_le"])))
        == expected
    )
    lookup = json.loads(
        subprocess.check_output(
            [
                args.bin / "emucap",
                "lookup-psp-elf-fetch",
                root,
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--image",
                image,
                "--address",
                hex(pc),
            ]
        )
    )
    assert (
        lookup["matched"]["first"]["ordinal"] == 0
        and lookup["initial_word"] == first["opcode"] == 0x3C083F80
    )
    return dict(
        server=status["server_build"],
        manifest_sha256=ref["manifest_sha256"],
        map={k: opening[k] for k in keys},
        instructions=closing["ordinal"],
        first_word=first["opcode"],
        first_file_offset=lookup["load_bytes"][0]["offset"],
        matching=lookup["matching_dispatches"],
        differing=lookup["differing_dispatches"],
        outside=lookup["unmapped_dispatches"],
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--native", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--scratch", type=Path)
    args = parser.parse_args()
    args.bin = args.bin.resolve()
    with tempfile.TemporaryDirectory(prefix="psp-primary-module-") as temp:
        work = Path(temp)
        if args.scratch:
            work = args.scratch.resolve()
            work.mkdir(exist_ok=False)
        prx = work / "test.prx"
        pbp = work / "test.pbp"
        subprocess.run(
            [
                sys.executable,
                ROOT / "_tests/native/psp-dispatch-fixture.py",
                "--source",
                args.source,
                "--output",
                prx,
            ],
            check=True,
        )
        elf = prx.read_bytes()
        shell = (args.source / "pspautotests/demos/controller.pbp").read_bytes()
        member = struct.unpack_from("<I", shell, 32)[0]
        package = bytearray(shell[:member] + elf)
        struct.pack_into("<I", package, 36, len(package))
        pbp.write_bytes(package + b"PSAR sentinel outside DATA.PSP")
        raw = run(args, work / "raw", prx, 0, elf)
        packed = run(args, work / "package", pbp, member, elf)
        assert (
            raw["instructions"] == packed["instructions"]
            and raw["map"]["segments_le"] == packed["map"]["segments_le"]
        )
        assert packed["first_file_offset"] == raw["first_file_offset"] + member
        args.output.write_text(json.dumps(dict(prx=raw, pbp=packed), indent=2) + "\n")


if __name__ == "__main__":
    main()
