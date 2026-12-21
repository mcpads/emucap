#!/usr/bin/env python3
"""Verify native 65816/SPC fetch and CPU-port order with two frame partitions."""
import argparse
import hashlib
import json
import os
import shutil
import socket
import struct
import subprocess
from pathlib import Path

from snes_spc_fixture import build_fixture
from support import McpProcess, ROOT, default_binary

CLASSES = [
    "frame_boundary",
    "snes_joint_bus_block",
    "snes_joint_bus_fence",
    "frame_completed",
]
ROW = struct.Struct("<QQQQI5H6B")


def collect(args, rom, out, partitions):
    out.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        EMUCAP_PORT=str(port),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    mcp = McpProcess(args.server.resolve(), env, out / "mcp.log")
    captures = []
    ordered = []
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
                name="joint-bus",
                sound=False,
                display=False,
            ),
        )
        try:
            assert (
                Path(launch["binary"]).resolve()
                == (args.binary or default_binary()).resolve()
            )
            status = mcp.tool("status", {})
            assert set(CLASSES) <= {
                e["id"] for e in status["recording_capability"]["event_classes"]
            }
            for i, frames in enumerate(partitions):
                request = dict(
                    origin="reset_release" if i == 0 else "next_frame_boundary",
                    frames=frames,
                    event_classes=CLASSES,
                    output_root=str(out),
                )
                run = mcp.tool(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=request,
                    ),
                    timeout=160,
                )
                path = Path(run["bundle_path"])
                manifest = json.loads((path / "manifest.json").read_bytes())
                assert manifest["terminal"]["integrity"] == "complete", manifest[
                    "terminal"
                ]
                report = json.loads(
                    subprocess.check_output(
                        [
                            args.cli,
                            "verify-snes-joint-bus",
                            path,
                            "--manifest-sha256",
                            run["manifest_sha256"],
                        ]
                    )
                )
                captures.append(
                    dict(
                        path=str(path),
                        manifest_sha256=run["manifest_sha256"],
                        report=report,
                    )
                )
                for file in sorted((path / "events").glob("*.ndjson")):
                    for line in file.read_bytes().splitlines():
                        e = json.loads(line)
                        if e["class"] == CLASSES[1]:
                            ordered.extend(
                                ROW.iter_unpack(bytes.fromhex(e["payload"]["data"]))
                            )
            if len(partitions) > 1:
                bad_request = dict(
                    origin="next_frame_boundary",
                    frames=1,
                    event_classes=CLASSES,
                    output_root=str(out),
                    limits=dict(max_events=4),
                )
                failed = mcp.tool(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=bad_request,
                    ),
                    timeout=160,
                )
                path = Path(failed["bundle_path"])
                failed_manifest = json.loads((path / "manifest.json").read_bytes())
                assert failed_manifest["terminal"][
                    "integrity"
                ] == "lossy" and failed_manifest["cleanup"]["hooks"] in [
                    "released",
                    "not_acquired",
                ], failed_manifest
                assert subprocess.run(
                    [
                        args.cli,
                        "verify-snes-joint-bus",
                        path,
                        "--manifest-sha256",
                        failed["manifest_sha256"],
                    ],
                    capture_output=True,
                ).returncode
            if len(partitions) > 1:
                assert (
                    captures[0]["report"]["frames"][-1]["closing"]
                    == captures[1]["report"]["frames"][0]["opening"]
                )
        finally:
            mcp.tool("stop", dict(launch_id=launch["launch_id"]))
    finally:
        mcp.close()
    (out / "captures.json").write_text(json.dumps(captures, indent=2))
    return ordered


def forge(args, out, capture, field, expected):
    source = Path(capture["path"])
    dest = out / ("invalid-" + field) / source.name
    shutil.copytree(source, dest)
    manifest_path = dest / "manifest.json"
    manifest = json.loads(manifest_path.read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    stream = dest / member["path"]
    events = [json.loads(line) for line in stream.read_bytes().splitlines()]
    if field == "closing-count":
        fence = next(
            e for e in events if e["class"] == CLASSES[2] and e["payload"]["closing"]
        )
        fence["payload"]["ports"] += 1
    else:
        payload = next(e for e in events if e["class"] == CLASSES[1])["payload"]
        data = bytearray.fromhex(payload["data"])
        if field == "global-order":
            data[0] ^= 1
        elif field == "opcode":
            data[47] ^= 1
        payload["data"] = data.hex()
    bytes_ = b"".join(
        json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
    )
    stream.write_bytes(bytes_)
    manifest["counters"]["bytes"] = member["bytes"] = len(bytes_)
    member["sha256"] = hashlib.sha256(bytes_).hexdigest()
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    manifest_path.write_bytes(raw)
    run = subprocess.run(
        [
            args.cli,
            "verify-snes-joint-bus",
            dest,
            "--manifest-sha256",
            hashlib.sha256(raw).hexdigest(),
        ],
        capture_output=True,
        text=True,
    )
    assert run.returncode and expected in run.stderr, run.stderr


def restore(args, out, rom):
    out.mkdir()
    binary = (args.binary or default_binary()).resolve()
    env = dict(
        os.environ,
        HOME=str(out),
        XDG_CONFIG_HOME=str(out),
        EMUCAP_JOINT_RESTORE=str(out),
    )
    with (out / "log").open("w") as log:
        subprocess.run(
            [
                binary,
                "--testRunner",
                "--timeout=15",
                "--debug.scriptWindow.allowIoOsAccess=true",
                "--donotSaveSettings",
                Path(__file__).with_name("snes-joint-restore.lua"),
                rom,
            ],
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=35,
            check=True,
        )
    data = [(out / f"rows-{n}").read_bytes() for n in range(2)]
    epochs = [int((out / f"epoch-{n}").read_text()) for n in range(2)]
    normalized = [
        b"".join(r[16:52] for r in (raw[i : i + 52] for i in range(0, len(raw), 52)))
        for raw in data
    ]
    assert (
        len(data[0]) > 0
        and len(data[0]) % 52 == 0
        and epochs[1] > epochs[0]
        and normalized[0] == normalized[1]
    )
    return dict(
        epochs=epochs,
        rows=len(data[0]) // 52,
        ordered_sha256=hashlib.sha256(normalized[0]).hexdigest(),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rom", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument(
        "--server", type=Path, default=ROOT / "target/release/emucap-mcp"
    )
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = args.rom.resolve() if args.rom else out / "fixture.sfc"
    if not args.rom:
        build_fixture(out)
    split = collect(args, rom, out / "split", [1, 1])
    whole = collect(args, rom, out / "whole", [2])
    # New processes may have run a different number of instructions before the requested reset.
    assert [r[2:] for r in split] == [r[2:] for r in whole]
    counts = [sum(row[10] == k for row in whole) for k in range(6)]
    if not args.rom:
        assert all(counts), counts
        for pc, op in [(0xFFC0, 0xCD), (0x400, 0xE8), (0x402, 0x8F)]:
            assert any(r[10] == 1 and (r[4], r[11]) == (pc, op) for r in whole)
        # The IPL posts AA; the CPU subsequently reads AA. The CPU publishes CC and the SPC reads CC.
        for write_kind, read_kind, v in [(5, 2, 0xAA), (3, 4, 0xCC)]:
            i = next(
                i
                for i, r in enumerate(whole)
                if r[10] == write_kind and r[4] % 4 == 0 and r[11] == v
            )
            assert any(
                r[10] == read_kind and r[4] % 4 == 0 and r[11] == v
                for r in whole[i + 1 :]
            )
    result = dict(
        rows=len(whole),
        counts=counts,
        ordered_sha256=hashlib.sha256(
            b"".join(ROW.pack(*r)[16:] for r in whole)
        ).hexdigest(),
    )
    if not args.rom:
        result["restore"] = restore(args, out / "restore", rom)
        cap = json.loads((out / "split" / "captures.json").read_bytes())[0]
        for field, reason in [
            ("global-order", "row ordinal"),
            ("opcode", "native row digest"),
            ("closing-count", "fence ordinal"),
        ]:
            forge(args, out, cap, field, reason)
    (out / "result.json").write_text(json.dumps(result, indent=2))
    print(json.dumps(result))


if __name__ == "__main__":
    main()
