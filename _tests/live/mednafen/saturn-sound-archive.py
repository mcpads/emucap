#!/usr/bin/env python3
"""Compare Saturn sound CPU native field archives, guest RAM and independent bounded history."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from host_identity import host_environment, verify_launch
from saturn_sound_guest import build, OPCODES, SOUND_SSP
from saturn_shared_reseal import reseal

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port

ring = importlib.import_module("saturn-sound-m68k")
OP = "saturn_sound_m68k_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]


def controls(cli, bundle):
    def mutate(rows, kind):
        ins = [e for e in rows if e["class"] == OP]
        f = [e for e in rows if e["class"] == FENCE]
        if kind == "missing_dispatch":
            rows.remove(ins[1])
            for i, e in enumerate(rows):
                e["sequence"] = i
        elif kind == "supervisor_stack":
            ins[0]["payload"]["a7"] ^= 4
        elif kind == "zero_epoch":
            for e in rows:
                if e["class"] in (OP, FENCE):
                    e["payload"]["epoch"] = 0
        elif kind == "power":
            f[1]["payload"]["disables"] += 1
        elif kind == "seam":
            f[2]["payload"]["reset_pending"] = not f[2]["payload"]["reset_pending"]
        else:
            f[1]["payload"]["ordinal"] += 1

    return reseal(
        cli,
        bundle,
        dict(
            missing_dispatch="native opcode ordinal mismatch",
            supervisor_stack="active stack pointer",
            power="power transitions",
            seam="opening fence differs",
            zero_epoch="native generation zero",
            count="field ordinal mismatch",
        ),
        mutate,
    )


def run(a, out, fw, cue, parts, expected, cutoff=False):
    out.mkdir()
    cli = a.bin / "emucap"
    env = host_environment(
        a.binary,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_SATURN_JP_BIOS=str(fw),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw.parent),
    )
    w = Witness(out, env, a.bin / "emucap-mcp")
    h = None
    try:
        w.process.initialize()
        h = w.launch_frozen("saturn", cue, media_members=["field.bin", "field.sbi"])
        verify_launch(h, a.binary)
        status = w.call("status")

        def record(n, limit=None):
            args = dict(
                frames=n,
                origin="next_frame_boundary",
                event_classes=CLASSES,
                output_root=str(out),
            )
            if limit is not None:
                args["limits"] = {"max_events": limit}
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=args,
                ),
            )

        restricted = None
        if cutoff:
            r = record(1, 8)
            assert r["integrity"] != "complete", r
            res = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    r["bundle_path"],
                    "--manifest-sha256",
                    r["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert res.returncode
            restricted = r["integrity"]
        refs = []
        rows = []
        bounds = []
        integrity = []
        for n in parts:
            before = ring.snapshot(w)
            r = record(n)
            assert r["integrity"] == "complete" and r["dropped"] == 0, r
            bundle = Path(r["bundle_path"])
            proof = json.loads(
                subprocess.check_output(
                    [
                        cli,
                        "verify-instruction-trace",
                        bundle,
                        "--manifest-sha256",
                        r["manifest_sha256"],
                    ]
                )
            )
            after = ring.snapshot(w)
            assert proof["producer_coverage"]["cpu"] == "sound_m68000"
            assert proof["instruction_records"] == after["next"] - before["next"]
            endpoints = proof["saturn_sound"]
            for point, snapshot in [
                (endpoints["start"], before),
                (endpoints["end"], after),
            ]:
                assert (
                    point["ordinal"],
                    point["tick"],
                    point["enabled"],
                    point["stopped"],
                ) == (
                    snapshot["next"],
                    snapshot["tick"],
                    snapshot["enabled"],
                    snapshot["stopped"],
                )
            for f in sorted((bundle / "events").glob("*.ndjson")):
                for line in f.open():
                    e = json.loads(line)
                    p = e["payload"]
                    if e["class"] == FENCE:
                        bounds.append(
                            [
                                e["frame"],
                                p["closing"],
                                p["ordinal"],
                                e["clock"]["tick"],
                                p["enabled"],
                                p["stopped"],
                                p["reset_pending"],
                                p["resets"],
                            ]
                        )
                    if e["class"] == OP:
                        assert p["a7"] == p["ssp"] == SOUND_SSP
                        rows.append(
                            dict(
                                ordinal=p["ordinal"],
                                tick=e["clock"]["tick"],
                                pc=p["pc"],
                                opcode=p["opcode"],
                                sr=p["sr"],
                                usp=p["usp"],
                                ssp=p["ssp"],
                                d=[p[f"d{i}"] for i in range(8)],
                                a=[p[f"a{i}"] for i in range(8)],
                            )
                        )
            if not cutoff:
                first = after["first_returned"]
                # The 0087 archive carries the CPU state. Newer diagnostic rows
                # also report RAM byte writers, which use a separate surface.
                for archived, diagnostic in zip(rows[first:], after["rows"], strict=True):
                    assert archived == {key: diagnostic[key] for key in archived}
            if not cutoff and n == 3 and expected == 4:
                integrity = controls(cli, bundle)
            refs.append({k: r[k] for k in ("bundle_path", "manifest_sha256")})
        if not cutoff:
            assert len(rows) == expected
            if expected == 4:
                assert [(r["pc"], r["opcode"]) for r in rows] == OPCODES
            if expected == 604:
                assert [r["d"][0] for r in rows if r["pc"] == 0x106] == list(range(300))
        else:
            assert not rows
        ram = w.call(
            "read_memory", dict(memory_type="workramh", address=0x1060, length=4)
        )["hex"]
        assert int(ram, 16) == {0: 0, 4: 8, 604: 300}[expected]
        index = out / "campaign.jsonl"
        index.write_text(
            "".join(
                json.dumps(row) + "\n"
                for row in [
                    dict(
                        origin="next_frame_boundary",
                        f_start=bounds[0][0],
                        f_end=bounds[-1][0] + 1,
                    ),
                    *refs,
                ]
            )
        )
        summary = json.loads(
            subprocess.check_output([cli, "verify-instruction-campaign", index])
        )
        assert summary["instruction_records"] == len(rows)
        return dict(
            host=h["host_build"],
            server_build=summary["runtime"]["server_build"],
            ram=ram,
            dispatches=len(rows),
            bounds=bounds,
            sha256=hashlib.sha256(json.dumps(rows).encode()).hexdigest(),
            resealed=integrity,
            cutoff=restricted,
        )
    finally:
        if h:
            w.call("stop", dict(launch_id=h["launch_id"]))
        w.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "bin", "binary", "output"):
        parser.add_argument("--" + key, type=Path, required=key != "binary")
    a = parser.parse_args()
    data = {}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for label, expect in [("sound", 4), ("off", 0), ("busy", 604)]:
            folder = root / label
            folder.mkdir()
            fw, cue = build(folder, expect > 0, expect == 604)
            results = [
                run(a, folder / k, fw, cue, parts, expect)
                for k, parts in [("split", [1, 2]), ("whole", [3])]
            ]
            assert (
                results[0]["sha256"] == results[1]["sha256"]
                and results[0]["bounds"] == results[1]["bounds"]
            )
            proof = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "compare-instruction-campaigns",
                        folder / "split/campaign.jsonl",
                        folder / "whole/campaign.jsonl",
                    ]
                )
            )
            data[label] = {**results[1], "dispatch_sha256": proof["dispatch_sha256"]}
            if expect == 604:
                data["limited"] = run(a, folder / "limited", fw, cue, [1], expect, True)
    a.output.write_text(json.dumps(data, indent=2) + "\n")


if __name__ == "__main__":
    main()
