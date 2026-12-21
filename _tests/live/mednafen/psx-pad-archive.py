"""Compare direct SIO byte transfers, R3000A dispatch and guest RAM across independent recordings."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import rewrite_member  # noqa: E402

from host_identity import ROOT, file_digest

pad = importlib.import_module("psx-pad-serial")
archive = importlib.import_module("psx-cop0-archive")
BYTE = "psx_direct_pad_byte"
FENCE = "psx_direct_pad_fence"
CLASSES = [
    "frame_boundary",
    archive.CPU,
    archive.CPU_FENCE,
    BYTE,
    FENCE,
    "frame_completed",
]
WORDS = [0xFFFF ^ ((i * 137) & 0xFFF9) for i in range(70)]


def capture(
    w,
    folder,
    origin,
    frames,
    words=None,
    expect_complete=True,
    save_start=None,
    limits=None,
):
    status = w.call("status")
    cap = status["recording_capability"]
    assert set(CLASSES) <= {c["id"] for c in cap["event_classes"]}, cap
    assert cap["poll_replay"] == "psx_direct_pad_replay_v1"
    req = dict(
        frames=frames, origin=origin, output_root=str(folder), event_classes=CLASSES
    )
    if limits is not None:
        req["limits"] = limits
    if save_start is not None:
        assert (
            origin == "external_save_alignment" and origin in cap["poll_replay_origins"]
        )
        req["save_start"] = save_start
        req["event_classes"] = [
            "psx_save_instruction_fence" if c == archive.CPU_FENCE else c
            for c in CLASSES
        ]
    if words is not None:
        req["poll_replay"] = dict(
            format=cap["poll_replay"],
            entries=[dict(selector=0x42, controller_word=word) for word in words],
        )
    result = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=req,
        ),
    )
    assert (result["integrity"] == "complete") == expect_complete, result
    return dict(
        bundle_path=result["bundle_path"], manifest_sha256=result["manifest_sha256"]
    )


def verify(cli, ref):
    return json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )


def tamper(cli, ref, expected_error="serial shift"):
    # The byte count and file hashes still match. The shift register must reject the changed wire bit.
    bundle = Path(ref["bundle_path"])
    manifest = bundle / "manifest.json"
    metadata = json.loads(manifest.read_bytes())
    (member,) = (m for m in metadata["members"] if m["role"] == "events")
    events = bundle / member["path"]
    changed = False
    with rewrite_member(events) as dest, events.open("rb") as source:
        for line in source:
            if not changed and BYTE.encode() in line:
                row = json.loads(line)
                if (
                    row["class"] == BYTE
                    and row["payload"]["phase_plus_one"] == 3
                    and row["payload"]["queued_before"] == 2
                ):
                    row["payload"]["pad_tx"] ^= 1
                    line = json.dumps(row, separators=(",", ":")).encode() + b"\n"
                    changed = True
            dest.write(line)
        assert changed
    member["sha256"] = file_digest(events)
    metadata["counters"]["bytes"] = member["bytes"] = events.stat().st_size
    manifest.write_text(json.dumps(metadata, separators=(",", ":")))
    check = subprocess.run(
        [
            cli,
            "verify-instruction-trace",
            bundle,
            "--manifest-sha256",
            file_digest(manifest),
        ],
        capture_output=True,
        text=True,
    )
    assert check.returncode and expected_error in check.stderr, check.stderr


def run(args, root):
    cli = args.bin / "emucap"
    exe, fw, n, _ = pad.fixture(root)
    with pad.save.launch(args, root / "reset", exe, fw) as w:
        ref = capture(w, root / "reset", "reset_release", 1, pad.WORDS)
        receipt = verify(cli, ref)["psx_serial"]
        assert receipt["replayed"] == 3 and receipt["closing"]["polls"] == 4
        wire = bytes(
            e["payload"]["pad_tx"]
            for e in archive.event_stream([ref])
            if e["class"] == BYTE
        )
        assert wire == pad.guest(w, n)
        assert wire == pad.expected(pad.WORDS[0]) + bytes.fromhex(
            "ff41ffff41"
        ) + pad.expected(pad.WORDS[2]) + pad.expected(65535)
        tamper(cli, ref)
    with pad.save.launch(args, root / "short", exe, fw) as w:
        capture(w, root / "short", "reset_release", 1, pad.WORDS[:2], False)
    with pad.save.launch(args, root / "long", exe, fw) as w:
        capture(w, root / "long", "reset_release", 1, [*pad.WORDS, 0xFFFF], False)

    game = root / "dense"
    game.mkdir()
    exe, fw, n, _ = pad.fixture(game, dense=True, gated=True)

    def release(w):
        w.call("step", dict(unit="frames", count=1))
        w.call(
            "write_memory", dict(memory_type="ram", address=pad.RAM + 0x200, hex="01")
        )

    with pad.save.launch(args, root / "natural", exe, fw) as w:
        release(w)
        first = capture(w, root / "natural", "next_frame_boundary", 1)
        seam = verify(cli, first)["psx_serial"]["closing"]
        k = seam["port0_polls"]
        assert 0 < k < len(WORDS) and seam["bytes"] == k * 5 - 1, seam
    indices = []
    for side, plans in [("split", [WORDS[:k], WORDS[k:]]), ("whole", [WORDS])]:
        folder = root / side
        with pad.save.launch(args, folder, exe, fw) as w:
            release(w)
            refs = [
                capture(
                    w, folder, "next_frame_boundary", 2 if side == "whole" else 1, words
                )
                for words in plans
            ]
            if side == "split":
                first_byte = next(
                    e["payload"]
                    for e in archive.event_stream(refs[1:])
                    if e["class"] == BYTE
                )
                assert (first_byte["queued_before"], first_byte["pad_tx"]) == (
                    1,
                    WORDS[k - 1] >> 8,
                )
            raw = bytes(
                e["payload"]["pad_tx"]
                for e in archive.event_stream(refs)
                if e["class"] == BYTE
            )
            assert len(raw) == n == 350 and raw == b"".join(map(pad.expected, WORDS))
            assert pad.guest(w, n + 1) == raw + b"\xa5"
            indices.append(archive.campaign(folder, refs))
    comparison = json.loads(
        subprocess.check_output([cli, "compare-instruction-campaigns", *indices])
    )
    summary = comparison["first"]["psx_serial"]
    assert summary["replayed"] == summary["closing"]["polls"] == 70
    assert (
        summary["closing"]["bytes"] == 350
        and comparison["second"]["psx_serial"] == summary
    )
    print(
        "PSX split/whole",
        comparison["first"]["instruction_records"],
        "instructions, seam",
        k,
        "polls,",
        seam["bytes"],
        "bytes; total 70 polls, 350 bytes",
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        run(args, Path(tmp))
