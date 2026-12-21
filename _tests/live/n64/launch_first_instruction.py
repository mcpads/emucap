#!/usr/bin/env python3
"""Record actual R4300 entry in SP DMEM and a cold split/whole pair of graphics tasks."""

import argparse
import hashlib
import json
import os
import shutil
import runpy
import subprocess
from pathlib import Path
from dispatch_recording import ROOT, Witness, free_port, OP, FENCE

LAUNCH = "n64_r4300_launch_fence"


def reseal(source, d, op, fence, field, kind):
    target = d / (kind + "-" + field) / source.name
    shutil.copytree(source, target)
    mp = target / "manifest.json"
    m = json.loads(mp.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    path = target / member["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        e = json.loads(line)
        v = e["payload"]
        if (kind == "task" and e["class"] == op) or (kind == "first" and e["class"] == op and v["ordinal"] == 0) or (
            kind not in ("first", "task")
            and e["class"] == fence
            and v["closing"] == (kind == "close")
        ):
            if isinstance(v[field], str):
                v[field] = ("1" if v[field][0] == "0" else "0") + v[field][1:]
            else:
                v[field] ^= 1
            lines[i] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
            break
    else:
        raise AssertionError((field, kind))
    data = b"".join(lines)
    path.write_bytes(data)
    member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    raw = json.dumps(m, separators=(",", ":")).encode()
    mp.write_bytes(raw)
    return target, hashlib.sha256(raw).hexdigest()


def reject_rehashed(cli, d, ref, *, op=OP, fence=LAUNCH, mutations=None, error="R4300"):
    source = Path(ref["bundle_path"])
    for field, kind in mutations or [
        ("ordinal", "open"),
        ("entry_opcode", "close"),
        ("opcode", "first"),
        ("physical_address", "first"),
        ("cp0_12", "first"),
    ]:
        target, digest = reseal(source, d, op, fence, field, kind)
        proc = subprocess.run(
            [
                cli,
                "verify-instruction-trace",
                target,
                "--manifest-sha256",
                digest,
            ],
            capture_output=True,
            text=True,
        )
        assert proc.returncode and error.casefold() in proc.stderr.casefold(), proc.stderr


def capture(d, binaries, native, image, parts, expect_loss, repo):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(repo),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_M64P_BIN=str(binaries / "emucap-mupen64plus"),
        EMUCAP_PORT=str(free_port()),
    )
    if native is None:
        env.pop("EMUCAP_M64P_ROOT", None)
        env.pop("EMUCAP_M64P_BIN", None)
    else:
        env["EMUCAP_M64P_ROOT"] = str(native)
    w = Witness(d, env, binaries / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="n64",
                content_path=str(image),
                display=False,
                sound=False,
                start_frozen=True,
            ),
        )
        status = w.call("status")
        e = status["launch_start"]
        assert (
            status["state"] == "frozen"
            and status["frame"] == 0
            and e["ordinal"] == e["tick"] == 0
            and e["pc"] == 0xA4000040
        ), e
        assert e["physical_address"] == 0x04000040 and e["controlled"]
        assert (
            e["ipl3_copy_source"]["matches_image"]
            and e["ipl3_copy_source"]["media_sha256"]
            == hashlib.sha256(image.read_bytes()).hexdigest()
        )
        if not parts:
            scheduled = w.call("reset")
            assert (
                scheduled["status"] == "scheduled"
                and scheduled["pc_phase"] == "request_boundary"
            ), scheduled
            after = w.call("status")
            assert (
                after["state"] == "frozen"
                and after["frame"] == 0
                and "launch_start" not in after
            ), after
            attempt = dict(
                frames=1,
                origin="launch_first_instruction",
                event_classes=["frame_boundary", OP, LAUNCH, "frame_completed"],
                output_root=str(d),
            )
            error = w.call(
                "debug",
                dict(
                    operation="record_window",
                    arguments=attempt,
                    known_capability_revision=after["capability_revision"],
                ),
                error=True,
            )
            return dict(scheduled=scheduled, rejection=error)
        records = []
        stream = []
        for i, n in enumerate(parts):
            args = dict(
                frames=n,
                origin="next_frame_boundary" if i else "launch_first_instruction",
                event_classes=[
                    "frame_boundary",
                    OP,
                    FENCE if i else LAUNCH,
                    "frame_completed",
                ],
                output_root=str(d),
                limits={"max_host_ms": 120000},
            )
            if expect_loss:
                args["limits"]["max_events"] = 16
            r = w.call(
                "debug",
                dict(
                    operation="record_window",
                    arguments=args,
                    known_capability_revision=status["capability_revision"],
                ),
            )
            records.append(r)
            cmd = [
                binaries / "emucap",
                "verify-instruction-trace",
                r["bundle_path"],
                "--manifest-sha256",
                r["manifest_sha256"],
            ]
            if not i and not expect_loss:
                cmd.extend(["--n64-launch-rom", image])
            proc = subprocess.run(cmd, capture_output=True, text=True)
            if expect_loss:
                assert (
                    r["execution_outcome"] == "loss_detected"
                    and r["integrity"] != "complete"
                    and r["dropped"] > 500000
                    and proc.returncode
                ), r
                break
            assert (
                r["integrity"] == "complete"
                and not r["dropped"]
                and not proc.returncode
            ), (r, proc.stderr)
            if not i:
                checked = json.loads(proc.stdout)["n64_hle_entry"]
                assert (
                    checked["verified_ipl3_word_file_offsets"]
                    == e["ipl3_copy_source"]["file_byte_offsets"]
                )
                wrong = d / "changed.z64"
                raw = bytearray(image.read_bytes())
                raw[-1] ^= 1
                wrong.write_bytes(raw)
                assert subprocess.run(
                    [*cmd[:-1], wrong], capture_output=True
                ).returncode
            for p in sorted((Path(r["bundle_path"]) / "events").glob("*.ndjson")):
                for line in p.read_bytes().splitlines():
                    event = json.loads(line)
                    if event["class"] == OP:
                        stream.append(event["payload"])
        if not expect_loss:
            assert [r["ordinal"] for r in stream] == list(range(len(stream)))
            first = stream[0]
            assert (
                first["pc"] == e["pc"]
                and first["physical_address"] == e["physical_address"]
                and first["opcode"] == e["entry_opcode"]
            )
            assert (
                first["delay_slot"] is False
                and first["cp0_12"] == 0x34000000
                and first["r29"] == 0xFFFFFFFFA4001FF0
            )
            path = d / "campaign.jsonl"
            path.write_text(
                "".join(
                    json.dumps(x) + "\n"
                    for x in [
                        dict(
                            origin="launch_first_instruction",
                            f_start=0,
                            f_end=sum(parts),
                        ),
                        *[
                            {k: r[k] for k in ("bundle_path", "manifest_sha256")}
                            for r in records
                        ],
                    ]
                )
            )
            subprocess.run(
                [binaries / "emucap", "verify-instruction-campaign", path],
                capture_output=True,
                check=True,
            )
        if parts == [1, 1] and not expect_loss:
            reject_rehashed(binaries / "emucap", d, records[0])
            retry = dict(
                frames=1,
                origin="launch_first_instruction",
                event_classes=["frame_boundary", OP, LAUNCH, "frame_completed"],
                output_root=str(d),
            )
            w.call(
                "debug",
                dict(
                    operation="record_window",
                    arguments=retry,
                    known_capability_revision=status["capability_revision"],
                ),
                error=True,
            )
        return dict(
            entry=e,
            records=records,
            dispatches=len(stream),
            content_sha256=hashlib.sha256(image.read_bytes()).hexdigest(),
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--bin", type=Path, required=True)
    ap.add_argument(
        "--native", type=Path, help="override the default native installation"
    )
    ap.add_argument("--repo", type=Path, default=ROOT)
    ap.add_argument("--stock-overflow", action="store_true")
    ap.add_argument("--order", choices=("z64", "v64", "n64"), default="z64")
    a = ap.parse_args()
    o = a.output.resolve()
    o.mkdir(parents=True, exist_ok=False)
    b = a.bin.resolve()
    repo = a.repo.resolve()
    n = a.native.resolve() if a.native else None
    package = n or repo / "adapters/mupen64plus/work/mupen64plus-bundle-src-2.6.0/test"
    make = runpy.run_path(
        str(ROOT / "_tests/live/n64/rendered-dispatch.py")
    )["early_task_rom"]
    unit = {"z64": 1, "v64": 2, "n64": 4}[a.order]
    rom = make()
    image = o / ("early-task." + a.order)
    image.write_bytes(
        b"".join(rom[i : i + unit][::-1] for i in range(0, len(rom), unit))
    )
    proof = {
        label: capture(o / label, b, n, image, parts, False, repo)
        for label, parts in [("split", [1, 1]), ("whole", [2])]
    }
    proof["comparison"] = json.loads(
        subprocess.check_output(
            [
                b / "emucap",
                "compare-instruction-campaigns",
                o / "split/campaign.jsonl",
                o / "whole/campaign.jsonl",
            ]
        )
    )
    proof["scheduled_reset"] = capture(
        o / "scheduled-reset", b, n, image, [], False, repo
    )
    if a.stock_overflow:
        proof["stock"] = capture(
            o / "stock", b, n, package / "m64p_test_rom.v64", [1], True, repo
        )
    sidecar = json.loads((package / "emucap-mupen64plus-build.json").read_bytes())
    for trial in (proof["whole"], proof["split"]):
        for record in trial["records"]:
            manifest = json.loads(
                (Path(record["bundle_path"]) / "manifest.json").read_bytes()
            )
            assert manifest["runtime"]["emulator_build"] == sidecar["core_sha256"]
            assert (
                manifest["runtime"]["emulator_patchset_sha256"]
                == sidecar["patchset_sha256"]
            )
    proof["native"] = {
        "discovery": "override" if n else "default",
        "core_sha256": sidecar["core_sha256"],
        "patchset_sha256": sidecar["patchset_sha256"],
    }
    (o / "result.json").write_text(json.dumps(proof, indent=2) + "\n")
