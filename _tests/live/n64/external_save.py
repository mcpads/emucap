#!/usr/bin/env python3
"""Bind two external-save R4300 origins and compare independent split/whole archives."""

import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from contextlib import contextmanager

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from dispatch_recording import CLASSES, OP


def read_json(path):
    return json.loads(path.read_bytes())


def first_boundary(ref, media):
    with (Path(ref["bundle_path"]) / "events/segment-000.ndjson").open() as events:
        for event in map(json.loads, events):
            if event["class"] == OP:
                p = event["payload"]
                anchor = {
                    k: p[k]
                    for k in (
                        "ordinal",
                        "pc",
                        "physical_address",
                        "opcode",
                        "delay_slot",
                        "hi",
                        "lo",
                        "fcr0",
                        "fcr31",
                        "llbit",
                    )
                }
                anchor.update(
                    tick=event["clock"]["tick"],
                    content_sha256=media,
                    gpr=[p[f"r{i}"] for i in range(32)],
                    fpr=[p[f"f{i}"] for i in range(32)],
                    cp0=[p[f"cp0_{i}"] for i in range(32)],
                )
                return anchor
    raise AssertionError("missing actual native opcode")


@contextmanager
def session(args, dirname):
    out = args.output / dirname
    out.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if args.native:
        env.update(
            EMUCAP_M64P_ROOT=str(args.native),
            EMUCAP_M64P_BIN=str(args.bin / "emucap-mupen64plus"),
        )
    else:
        env.pop("EMUCAP_M64P_ROOT", None)
        env.pop("EMUCAP_M64P_BIN", None)
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(system="n64", content_path=str(args.rom), display=False, sound=False),
        )
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        # The rendered-task frame counter belongs to the frontend generation and
        # continues across restore. Compare the same native frame interval.
        frame = w.call("step", dict(unit="frames", count=1))["frame"]
        assert frame <= 90, frame
        while frame < 90:
            frame = w.call("step", dict(unit="frames", count=min(30, 90 - frame)))[
                "frame"
            ]
        status = w.call("status")
        assert "external_save_alignment" in status["recording_capability"]["origins"]

        def record(start=None, frames=1, error=False, classes=CLASSES, plan=None):
            params = dict(
                origin="external_save_alignment" if start else "next_frame_boundary",
                frames=frames,
                event_classes=classes,
                output_root=str(out),
            )
            if plan is not None:
                params["poll_replay"] = plan
            if start:
                params["save_start"] = start
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=params,
                ),
                error=error,
            )

        yield w, record, out
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def verify(cli, ref):
    return subprocess.run(
        [
            cli,
            "verify-instruction-trace",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        ],
        capture_output=True,
        text=True,
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ["rom", "state", "output"]:
        p.add_argument("--" + key, type=lambda x: Path(x).resolve(), required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument(
        "--native", type=Path, help="use an isolated candidate native runtime"
    )
    args = p.parse_args()
    args.output.mkdir(parents=True)
    cli = args.bin / "emucap"
    image = args.state.read_bytes()
    identity = dict(
        path=str(args.state), bytes=len(image), sha256=hashlib.sha256(image).hexdigest()
    )
    media = hashlib.sha256(args.rom.read_bytes()).hexdigest()
    with session(args, "calibration") as (w, record, out):
        w.call(
            "load_state", dict(path=str(args.state), expected_sha256=identity["sha256"])
        )
        assert w.call("get_state")["restored_first_dispatch"] is None
        w.call("step", dict(unit="frames", count=1))
        zero = w.call("get_state")["restored_first_dispatch"]
        one = first_boundary(record(), media)
        assert (
            zero["content_sha256"] == one["content_sha256"] == media
            and zero["ordinal"] == 0 < one["ordinal"]
        )
        starts = [
            dict(identity, alignment_frames=i, alignment=a)
            for i, a in enumerate((zero, one))
        ]
        results = []
        for start in starts:
            ref = record(start)
            checked = verify(cli, ref)
            assert ref["integrity"] == "complete" and checked.returncode == 0, (
                ref,
                checked.stderr,
            )
            receipt = json.loads(checked.stdout)
            assert (Path(ref["bundle_path"]) / "initial.state").read_bytes() == image
            assert first_boundary(ref, media) == start["alignment"] and receipt[
                "save_start"
            ] == {k: v for k, v in start.items() if k != "path"}
            results.append(dict(ref=ref, receipt=receipt))
        # Offline re-verification requires the published external save member.
        source = Path(results[0]["ref"]["bundle_path"])
        dest = out / "damaged" / source.name
        shutil.copytree(source, dest)
        (dest / "initial.state").chmod(0o600)
        (dest / "initial.state").write_bytes(image[:-1])
        assert verify(cli, dict(results[0]["ref"], bundle_path=str(dest))).returncode
        negative = {}
        for field in ("pc", "opcode", "tick", "gpr", "cp0", "fpr"):
            start = copy.deepcopy(starts[0])
            a = start["alignment"]
            if field in ("gpr", "cp0", "fpr"):
                a[field][5] ^= 1
            else:
                a[field] ^= 4 if field == "pc" else 1
            rejected = record(start)
            assert (
                rejected["integrity"] != "complete" and verify(cli, rejected).returncode
            )
            manifest = read_json(Path(rejected["bundle_path"]) / "manifest.json")
            assert "first actual R4300 dispatch" in manifest["terminal"]["reason"]
            negative[field] = rejected
        state = w.call("get_state")
        for bad in [
            dict(starts[0], sha256="0" * 64),
            dict(starts[0], bytes=len(image) + 1),
            dict(starts[0], alignment=dict(zero, content_sha256="0" * 64)),
        ]:
            record(bad, error=True)
            assert w.call("get_state") == state
    indexes = []
    for name, parts in [("split", [1, 1]), ("whole", [2])]:
        with session(args, name) as (_, record, out):
            refs = [record(starts[0], parts[0])]
            for count in parts[1:]:
                refs.append(record(frames=count))
            assert all(r["integrity"] == "complete" for r in refs)
            scopes = [
                read_json(Path(r["bundle_path"]) / "manifest.json")["scope"]
                for r in refs
            ]
            rows = [
                dict(
                    origin="external_save_alignment",
                    f_start=scopes[0]["f_start"],
                    f_end=scopes[-1]["f_end"],
                )
            ]
            rows.extend(
                {k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in refs
            )
            index = out / "campaign.jsonl"
            index.write_text("".join(json.dumps(j) + "\n" for j in rows))
            indexes.append(index)
    comparison = json.loads(
        subprocess.check_output([cli, "compare-instruction-campaigns", *indexes])
    )
    (args.output / "result.json").write_text(
        json.dumps(
            dict(positive=results, invalid_boundaries=negative, comparison=comparison),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
