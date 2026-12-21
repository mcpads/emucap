#!/usr/bin/env python3
"""Record both SH-2s and serviced work-RAM MOV.L operands in one strict archive."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import saturn_shared_reseal
import campaign_stream
from host_identity import host_environment, verify_launch
from observation_speed import Witness, free_port

guest = importlib.import_module("saturn-shared-ram")
OP = "saturn_scheduler_instruction"
BUS = "saturn_shared_ram_access"
CLASSES = [
    "frame_boundary",
    OP,
    OP + "_fence",
    BUS,
    "saturn_shared_ram_fence",
    "frame_completed",
]


def arm(a, root, firmware, cue, widths, arm_no, verifier):
    root.mkdir()
    session = Witness(
        root,
        host_environment(
            a.binary,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(root / "home"),
            EMUCAP_MEDNAFEN_FIRMWARE=str(firmware.parent),
            EMUCAP_SATURN_JP_BIOS=str(firmware),
        ),
        a.bin / "emucap-mcp",
    )

    def record(frames, **options):
        return session.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=session.call("status")["capability_revision"],
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=frames,
                    event_classes=CLASSES,
                    output_root=str(root),
                    **options,
                ),
            ),
        )

    h = None
    try:
        session.process.initialize()
        h = session.launch_frozen(
            "saturn", cue, media_members=["field.bin", "field.sbi"]
        )
        verify_launch(h, a.binary)
        campaign_stream.begin(verifier, "next_frame_boundary", 0, sum(widths))
        before = guest.snapshot(session)
        seq = []
        lanes = [0, 0]
        total = 0
        for i, n in enumerate(widths, 1):
            r = record(n)
            assert r["integrity"] == "complete", r
            path = Path(r["bundle_path"])
            checked = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        path,
                        "--manifest-sha256",
                        r["manifest_sha256"],
                    ]
                )
            )
            accesses = []
            for f in sorted((path / "events").glob("*.ndjson")):
                with f.open() as source:
                    for line in source:
                        event = json.loads(line)
                        p = event["payload"]
                        if event["class"] == OP:
                            lanes[p["cpu"]] += 1
                        if event["class"] == BUS:
                            accesses.append(
                                [
                                    p[x]
                                    for x in [
                                        "ordinal",
                                        "cpu",
                                        "owner_ordinal",
                                        "owner_tick",
                                        "pc",
                                        "opcode",
                                        "address",
                                        "value",
                                        "write",
                                    ]
                                ]
                            )
            if arm_no == 2 and accesses:
                saturn_shared_reseal.controls(a.bin / "emucap", path)
            after = guest.snapshot(session)
            assert accesses == guest.interval(before, after, n)
            span = checked["saturn_shared"]
            assert span["end"]["accesses"] == [after["master"][2:], after["slave"][2:]]
            before = after
            seq += accesses
            total += n
            campaign_stream.release_window(verifier, r, root, arm_no, i, total)
        ram = session.call(
            "read_memory", dict(memory_type="workramh", address=0x1050, length=8)
        )["hex"]
        if arm_no == 2:
            cutoff = record(1, limits={"max_events": 4})
            assert cutoff["integrity"] != "complete"
            refused = subprocess.run(
                [
                    a.bin / "emucap",
                    "verify-instruction-trace",
                    cutoff["bundle_path"],
                    "--manifest-sha256",
                    cutoff["manifest_sha256"],
                ],
                capture_output=True,
                text=True,
            )
            assert refused.returncode != 0
            before_recovery = guest.snapshot(session)
            recovered = record(1)
            r = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        recovered["bundle_path"],
                        "--manifest-sha256",
                        recovered["manifest_sha256"],
                    ]
                )
            )
            assert r["saturn_shared"]["start"]["accesses"] == [
                before_recovery[lane][2:] for lane in ("master", "slave")
            ]
        return dict(
            lanes=lanes,
            services=len(seq),
            read_values=[row[7] for row in seq if not row[8]],
            ram=ram,
        )
    finally:
        try:
            if h:
                session.call("stop", dict(launch_id=h["launch_id"]))
        finally:
            session.process.close()


def check(a, root, competing, masked):
    root.mkdir()
    firmware, cue = guest.firmware(root, competing, masked)
    with campaign_stream.compare(a.bin / "emucap") as verifier:
        split = arm(a, root / "split", firmware, cue, [2, 2], 1, verifier)
        whole = arm(a, root / "whole", firmware, cue, [4], 2, verifier)
        proof = campaign_stream.finish(verifier)
    assert split == whole
    if masked:
        assert whole["services"] == 0 and whole["ram"] == "00" * 8
    else:
        want = guest.COMPETING if competing else guest.MASTER_WORD
        assert whole["read_values"] == [0, want] + [guest.SLAVE_WORD, want] * 3
        assert whole["ram"] == f"{guest.SLAVE_WORD:08x}{want:08x}"
        assert whole["services"] == (20 if competing else 16)
    return dict(**whole, comparison=proof)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ["repo", "bin", "output"]:
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="saturn-joint-") as tmp:
        result = {
            k: check(a, Path(tmp) / k, c, m)
            for k, c, m in [
                ("single", False, False),
                ("competing", True, False),
                ("masked", False, True),
            ]
        }
    a.output.write_text(json.dumps(result, indent=2) + "\n")
