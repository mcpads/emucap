"""Prove which HuC6280 instruction bytes reach the CPU in a managed HuCard recording."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

CPU = "pce_hucard_program_instruction"
FENCE = "pce_hucard_program_fence"


def guest(path):
    # At reset MPR7 selects HuCard page 0. Map MPR1 to WRAM and MPR2 to HuCard page 1.
    rom = bytearray(65536)
    code = bytes.fromhex(
        "78 a9f8 5302 a901 5304 a2ff 9a "
        "a900 d002 f002 eaea 200041 "
        "7300e020200100 830120 6c70e0"
    )
    rom[: len(code)] = code
    rom[0x70:0x72] = bytes.fromhex("80e0")
    rom[0x80:0x83] = bytes.fromhex("4c80e0")
    rom[0x2100:0x2103] = bytes.fromhex("a94260")
    rom[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(rom)


def run(args):
    folder = args.output.resolve()
    folder.mkdir(parents=True, exist_ok=False)
    media = args.rom or folder / "guest.pce"
    if not args.rom:
        guest(media)
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="pce",
                content_path=str(media.resolve()),
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        verify_launch(launch, args.binary)
        status = w.call("status")
        ids = ["frame_boundary", CPU, FENCE, "frame_completed"]
        assert set(ids) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    origin="reset_release",
                    frames=1,
                    event_classes=ids,
                    output_root=str(folder),
                ),
            ),
        )
        assert ref["integrity"] == "complete", ref
        bundle = Path(ref["bundle_path"])
        verify_bundle_host(bundle, launch)
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()

    def cli(archive, digest, ordinal, rom=media):
        return subprocess.run(
            [
                args.bin / "emucap",
                "verify-pce-hucard-decode",
                archive,
                "--manifest-sha256",
                digest,
                "--rom",
                rom,
                "--ordinal",
                str(ordinal),
            ],
            capture_output=True,
            text=True,
        )

    rows = [
        json.loads(line)
        for file in sorted((bundle / "events").glob("*.ndjson"))
        for line in file.read_bytes().splitlines()
    ]
    ops = [r["payload"] for r in rows if r["class"] == CPU]
    fences = [r["payload"] for r in rows if r["class"] == FENCE]
    assert len(fences) == 2 and fences[0]["stream_reads"] == 0
    assert (
        len(ops) == fences[1]["fetch_rows"]
        and sum(int(r["program_le"][:2], 16) for r in ops) == fences[1]["stream_reads"]
    )

    receipts = []
    selected = (
        [(r["ordinal"], None) for r in ops[:3]]
        if args.rom
        else [
            (next(r["ordinal"] for r in ops if r["pc"] == pc), encoding)
            for pc, encoding in [
                (0xE00E, "d0"),
                (0xE010, "f002"),
                (0xE014, "200041"),
                (0x4100, "a942"),
                (0x4102, "60"),
                (0xE017, "7300e020200100"),
                (0xE01E, "830120"),
                (0xE021, "6c70e0"),
                (0xE080, "4c80e0"),
            ]
        ]
    )
    for ordinal, encoding in selected:
        result = cli(bundle, ref["manifest_sha256"], ordinal)
        assert result.returncode == 0, result.stderr
        row = json.loads(result.stdout)
        if encoding is not None:
            assert row["serviced_bytes"] == encoding, row
            proj = row["projection"]
            expected = {
                0xE00E: 0xE010,
                0xE010: 0xE014,
                0xE014: 0x4100,
                0x4100: 0x4102,
                0x4102: 0xE017,
                0xE017: 0xE01E,
                0xE01E: 0xE021,
                0xE021: 0xE080,
                0xE080: 0xE080,
            }
            assert row["observed_next_pc"] == expected[row["pc"]], row
            if encoding == "d0":
                assert (
                    proj["condition_taken"] is False
                    and proj["successor_matches_fallthrough"]
                )
            else:
                assert proj["decode_status"] == "complete"
            if encoding in ("f002", "200041", "4c80e0"):
                assert proj["observed_successor_matches_direct_target"], row
            if row["pc"] == 0x4100:
                assert (
                    row["opcode_file_offset"] == 0x2100
                    and row["operand_reads"][0]["file_offset"] == 0x2101
                )
        receipts.append(row)
    if not args.rom:
        # Keep string lengths stable while changing only an equivalent raw file byte assignment.
        copy = folder / "forgery" / bundle.name
        shutil.copytree(bundle, copy)
        mf = copy / "manifest.json"
        m = json.loads(mf.read_bytes())
        member = next(x for x in m["members"] if x["role"] == "events")
        events = copy / member["path"]
        lines = events.read_bytes().splitlines(keepends=True)
        for i, line in enumerate(lines):
            event = json.loads(line)
            if event["class"] == CPU and event["payload"]["pc"] == 0xE010:
                original = event["payload"]["program_le"]
                packed = bytearray.fromhex(original)
                assert int.from_bytes(packed[17:21], "little") == 17
                packed[17:21] = (15).to_bytes(4, "little")
                assert media.read_bytes()[17] == media.read_bytes()[15]
                lines[i] = line.replace(original.encode(), packed.hex().encode())
                break
        else:
            raise AssertionError("missing taken branch")
        data = b"".join(lines)
        events.write_bytes(data)
        member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
        mf.write_text(json.dumps(m, separators=(",", ":")))
        failed = cli(copy, hashlib.sha256(mf.read_bytes()).hexdigest(), selected[1][0])
        assert (
            failed.returncode
            and "native HuCard fetch count or digest differs" in failed.stderr
        ), failed.stderr
        shutil.rmtree(copy.parent)
    summary = dict(
        records=len(ops),
        stream_reads=fences[-1]["stream_reads"],
        manifest_sha256=ref["manifest_sha256"],
        host_build=launch["host_build"],
        selected=receipts,
    )
    (folder / "result.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--rom", type=Path)
    run(p.parse_args())
