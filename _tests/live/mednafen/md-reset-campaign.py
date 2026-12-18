#!/usr/bin/env python3
"""Compare independent, differently partitioned MD reset-to-VBlank campaigns."""
import argparse
import hashlib
import json
import runpy
import socket
import struct
import subprocess
import sys
from pathlib import Path

from host_identity import host_environment, verify_bundle_host, verify_launch
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mesen2"))
from support import campaign_member_path

support = runpy.run_path(str(Path(__file__).with_name("md-instruction-recording.py")))


SETUP = [(0x200, 0x33FC), (0x208, 0x46FC), (0x20C, 0x4E72)]
RESUME = [(0x210, 0x60FA), (0x20C, 0x4E72)]


def fixture(path, busy):
    support["fixture"](path, interrupt=True)
    if not busy:
        return [(0x300, 0x4E73)] + RESUME
    rom = bytearray(path.read_bytes())
    # MOVEQ #63,D0; DBRA D0,self; RTE. Each accepted IRQ executes 64 DBRAs.
    rom[0x300:0x308] = bytes.fromhex("703f 51c8 fffe 4e73")
    checksum = sum(word for word, in struct.iter_unpack(">H", rom[0x200:])) & 0xFFFF
    struct.pack_into(">H", rom, 0x18E, checksum)
    path.write_bytes(rom)
    return [(0x300, 0x703F)] + [(0x302, 0x51C8)] * 64 + [(0x306, 0x4E73)] + RESUME


def check_guest(bundle, begin_frame, frames, resumed):
    first = None
    end_frame = begin_frame + frames
    frame = begin_frame
    slot = 0
    ordinal = 0 if frame == 0 else len(SETUP) + (frame - 1) * len(resumed)
    for segment in sorted((bundle / "events").glob("segment-*.ndjson")):
        with segment.open() as events:
            for event in map(json.loads, events):
                if event["class"] != "md_cpu_instruction":
                    continue
                program = SETUP if frame == 0 else resumed
                payload = event["payload"]
                assert event["frame"] == frame and frame < end_frame, event
                assert (payload["pc"], payload["opcode"]) == program[slot], event
                assert payload["ordinal"] == ordinal, event
                if ordinal == 0:
                    assert payload["a7"] == payload["ssp"] == 0xFF8000, payload
                    assert event["clock"]["tick"] == 16, event
                    first = event
                elif payload["opcode"] == 0x51C8:
                    assert (payload["d0"] & 0xFFFF) == 64 - slot, event
                ordinal += 1
                slot += 1
                if slot == len(program):
                    slot = 0
                    frame += 1
    assert (frame, slot) == (end_frame, 0), (frame, slot, end_frame)
    return first


def run_campaign(repo, binaries, output, cartridge, total, window, resumed):
    output.mkdir()
    bundles = output / "bundles"
    bundles.mkdir()
    movie = output / "neutral.movie"
    movie.write_text("".join(f"{i}:\n" for i in range(window)))
    movie_sha256 = hashlib.sha256(movie.read_bytes()).hexdigest()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    env = host_environment(
        None,
        EMUCAP_EMU_HOME=str(output / "home"),
        EMUCAP_PORT=str(port),
        EMUCAP_REPO_ROOT=str(repo),
    )
    cli = binaries / "emucap"
    mcp = support["McpProcess"](binaries / "emucap-mcp", env, output / "mcp.log")
    index = output / "index.jsonl"
    launch = None
    chain = bytes(32)
    first = None
    try:
        mcp.initialize()
        mcp.tool("bootstrap", {})
        launch = mcp.tool(
            "launch",
            dict(
                system="md",
                content_path=str(cartridge),
                name="md-reset-campaign",
                start_frozen=True,
                display=False,
                sound=False,
                execution_profile="repeatable",
            ),
        )
        verify_launch(launch, None)
        for i in range(total // window):
            status = mcp.tool("status", {})
            origin = "next_frame_boundary" if i else "reset_release"
            params = dict(
                frames=window,
                origin=origin,
                input_path=str(movie),
                require_repeatable=origin == "reset_release",
                event_classes=support["CLASSES"],
                output_root=str(bundles),
            )
            captured = mcp.tool(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=params,
                ),
            )
            assert captured["integrity"] == "complete", captured
            bundle = Path(captured["bundle_path"])
            verify_bundle_host(bundle, launch)
            manifest = json.loads((bundle / "manifest.json").read_bytes())
            assert (
                manifest["runtime"]["execution_profile"]["id"]
                == "mednafen_md_repeatable"
            )
            assert manifest["request"]["input_movie"]["sha256"] == movie_sha256
            assert manifest["loss"] == dict(
                dropped=0, truncated=False, first_sequence_gap=None
            )
            digest = captured["manifest_sha256"]
            with index.open("a") as stream:
                if not i:
                    start = manifest["scope"]["f_start"]
                    stream.write(
                        json.dumps(
                            dict(origin=origin, f_start=start, f_end=start + total)
                        )
                        + "\n"
                    )
                stream.write(
                    json.dumps(
                        dict(
                            bundle_path=campaign_member_path(bundle, output),
                            manifest_sha256=digest,
                        )
                    )
                    + "\n"
                )
            observed = check_guest(bundle, i * window, window, resumed)
            if i == 0:
                first = observed
            chain = hashlib.sha256(
                b"emucap-instruction-campaign-v1\0" + chain + bytes.fromhex(digest)
            ).digest()
        # Advancing outside the recording breaks the native fence lineage.
        mcp.tool("step", {"unit": "frames", "count": 1})
        status = mcp.tool("status", {})
        try:
            mcp.tool(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=params,
                ),
            )
        except RuntimeError as exc:
            assert "immediately adjacent verified interval" in str(exc), exc
        else:
            raise AssertionError(
                "native accepted a continuation after an unrecorded frame"
            )
    finally:
        try:
            if launch:
                assert mcp.tool("stop", {"launch_id": launch["launch_id"]})["stopped"]
        finally:
            mcp.close()
    cmd = [cli, "verify-instruction-campaign"]
    receipt = json.loads(subprocess.check_output([*cmd, index]))
    assert (
        receipt["windows"] == total // window and receipt["chain_sha256"] == chain.hex()
    )
    assert (
        receipt["start"]["ordinal"] == 0
        and receipt["instruction_records"] == receipt["end"]["ordinal"]
    )
    assert receipt["instruction_records"] > total, receipt
    lines = index.read_text().splitlines()
    negative = output / "missing-middle.jsonl"
    negative.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    rejected = subprocess.run([*cmd, negative], capture_output=True, text=True)
    assert rejected.returncode != 0 and "seam mismatch" in rejected.stderr, rejected
    entry = json.loads(lines[2])
    entry["manifest_sha256"] = "0" * 64
    lines[2] = json.dumps(entry)
    forged = output / "wrong-manifest.jsonl"
    forged.write_text("\n".join(lines) + "\n")
    bad_hash = subprocess.run([*cmd, forged], capture_output=True, text=True)
    assert bad_hash.returncode and "digest mismatch" in bad_hash.stderr, bad_hash
    return dict(
        receipt=receipt,
        first=first,
        missing_window_rejection=rejected.stderr.strip(),
        wrong_manifest_rejection=bad_hash.stderr.strip(),
        host_build=launch["host_build"],
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=support["ROOT"])
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument("--window", type=int, default=120)
    parser.add_argument(
        "--busy",
        action="store_true",
        help="execute a checked 64-iteration loop in each VBlank handler",
    )
    args = parser.parse_args()
    if (
        not 1 <= args.window <= 150
        or args.frames % (2 * args.window)
        or args.frames < 6 * args.window
    ):
        parser.error(
            "use a window of 1..150 frames and a total divisible by at least three double windows"
        )
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / "irq.md"
    resumed = fixture(rom, args.busy)
    runs = [
        run_campaign(
            args.repo.resolve(),
            args.bin.resolve(),
            out / name,
            rom,
            args.frames,
            window,
            resumed,
        )
        for name, window in (("short", args.window), ("long", 2 * args.window))
    ]
    comparison = json.loads(
        subprocess.check_output(
            [
                args.bin / "emucap",
                "compare-instruction-campaigns",
                out / "short/index.jsonl",
                out / "long/index.jsonl",
            ]
        )
    )
    result = dict(
        frames=args.frames,
        sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
        runs=runs,
        comparison=comparison,
    )
    (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
