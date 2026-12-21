"""Qualify the six-class PSX COP0 producer with diagnostic history, a real handler seam and VBlank."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import struct
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from recording_copy import copy_recording  # noqa: E402
import subprocess

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

cop = importlib.import_module("psx-cop0-transitions")
vblank = importlib.import_module("psx-vblank-admission")
CPU = "psx_cpu_instruction"
CPU_FENCE = "psx_instruction_fence"
EVENT = "psx_cop0_transition"
FENCE = EVENT + "_fence"
CLASSES = ["frame_boundary", CPU, CPU_FENCE, EVENT, FENCE, "frame_completed"]
KINDS = ["instruction_exception", "interrupt", "fetch_address_error", "rfe"]


def capture(w, folder, origin, frames):
    status = w.call("status")
    assert set(CLASSES) <= {
        c["id"] for c in status["recording_capability"]["event_classes"]
    }
    result = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=dict(
                frames=frames,
                origin=origin,
                event_classes=CLASSES,
                output_root=str(folder),
            ),
        ),
    )
    assert result["integrity"] == "complete", result
    return dict(
        bundle_path=result["bundle_path"], manifest_sha256=result["manifest_sha256"]
    )


def event_stream(refs):
    for ref in refs:
        bundle = Path(ref["bundle_path"])
        assert file_digest(bundle / "manifest.json") == ref["manifest_sha256"]
        for segment in sorted((bundle / "events").glob("*.ndjson")):
            with segment.open() as stream:
                for line in stream:
                    yield json.loads(line)


def trace(refs, base_tick=0, base_cpu=0, base_count=0):
    digest = hashlib.sha256()
    rows = []
    n = 0
    first = None
    last = None
    owner = None
    pending = None
    indices = []
    for e in event_stream(refs):
        cls = e["class"]
        p = e["payload"]
        if cls == FENCE:
            indices.append(p["count"])
        if cls not in (CPU, EVENT):
            continue
        d = dict(p)
        del d["epoch"]
        tick = e["clock"]["tick"]
        if cls == CPU:
            n += 1
            if first is None:
                first = p
            last = p
            owner = (p, tick)
            d["ordinal"] -= base_cpu
            if pending is not None:
                assert p["pc"] == pending and tick >= rows[-1]["tick"]
                pending = None
        else:
            if p["kind"] in (0, 3):
                o, t = owner
                assert (
                    p["pc"],
                    p["opcode"],
                    p["fetch_tick"],
                    p["sr_before"],
                    p["next_cpu_ordinal"],
                ) == (o["pc"], o["opcode"], t, o["sr"], o["ordinal"] + 1)
            else:
                assert owner is None or owner[0]["ordinal"] < p["next_cpu_ordinal"]
            if p["kind"] == 2:
                assert p["opcode"] == p["fetch_tick"] == 0 and p["pc"] & 3
            else:
                d["fetch_tick"] -= base_tick
            if p["kind"] == 3:
                assert p["handler"] == p["code"] == 0
            rows.append(p)
            owner = None
            pending = p["next_pc"] if p["kind"] == 3 else p["handler"]
            assert tick == p["tick"]
            d["index"] -= base_count
            d["next_cpu_ordinal"] -= base_cpu
            d["tick"] -= base_tick
        digest.update(
            json.dumps(
                [cls, tick - base_tick, d], sort_keys=True, separators=(",", ":")
            ).encode()
            + b"\n"
        )
    assert indices and len(indices) % 2 == 0 and indices[1:-1:2] == indices[2::2]
    assert [r["index"] for r in rows] == list(range(indices[0], indices[-1]))
    return dict(
        digest=digest.hexdigest(),
        instructions=n,
        rows=rows,
        first=first,
        last=last,
        pending=pending,
    )


def inspect(w, ref, launch):
    verify_bundle_host(Path(ref["bundle_path"]), launch)
    result = trace([ref])
    h = cop.history(w)
    tail = [r for r in h["events"] if r["index"] >= result["rows"][0]["index"]]
    assert h["count"] == result["rows"][-1]["index"] + 1
    for d, p in zip(tail, result["rows"][-len(tail) :], strict=True):
        assert KINDS[p["kind"]] == d["kind"]
        for k, v in d.items():
            if k in ("kind", "cpu_ordinal"):
                continue
            assert p[k] == (0 if v is None else v)
    return result


def seam_firmware(folder):
    # The 108 actual NOPs phase the second frame to end directly after a real
    # SYSCALL. The following independent frame starts at its RAM handler vector.
    exe, firmware = cop.fixture(folder, True)
    for f in firmware.glob("*.bin"):
        bios = bytearray(f.read_bytes())

        def jump(off):
            return 0x08000000 | ((cop.BASE + off) >> 2 & 0x3FFFFFF)

        struct.pack_into("<I", bios, 0, jump(0x8000))
        struct.pack_into("<II", bios, 0x8000 + 4 * 108, jump(0x400), 0)
        f.write_bytes(bios)
    return exe, firmware


def campaign(folder, refs):
    path = folder / "campaign.ndjson"
    path.write_text(
        "".join(
            json.dumps(x) + "\n"
            for x in [dict(origin="next_frame_boundary", f_start=1, f_end=3), *refs]
        )
    )
    return path


def verify_handler_seam(cli, refs):
    # The second window starts at the handler. Only the previous window
    # witnesses the EPC that this first dispatch must inherit.
    source = Path(refs[1]["bundle_path"])
    with tempfile.TemporaryDirectory() as scratch:
        folder = Path(scratch)
        bundle = folder / source.name
        copy_recording(source, bundle)
        manifest = bundle / "manifest.json"
        metadata = json.loads(manifest.read_bytes())
        (member,) = (m for m in metadata["members"] if m["role"] == "events")
        events = bundle / member["path"]
        changed = False
        with (source / member["path"]).open("rb") as src, events.open("wb") as dest:
            for line in src:
                if not changed:
                    row = json.loads(line)
                    if row["class"] == CPU:
                        assert row["payload"]["pc"] == 0x80000080
                        row["payload"]["epc"] ^= 4
                        line = json.dumps(row, separators=(",", ":")).encode() + b"\n"
                        changed = True
                dest.write(line)
        assert changed
        member["sha256"] = file_digest(events)
        metadata["counters"]["bytes"] = member["bytes"] = events.stat().st_size
        manifest.write_text(json.dumps(metadata, separators=(",", ":")))
        digest = file_digest(manifest)
        subprocess.run(
            [cli, "verify-instruction-trace", bundle, "--manifest-sha256", digest],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        index = campaign(
            folder, [refs[0], dict(bundle_path=str(bundle), manifest_sha256=digest)]
        )
        result = subprocess.run(
            [cli, "verify-instruction-campaign", index], capture_output=True, text=True
        )
        assert (
            result.returncode and "continuation EPC or CAUSE differs" in result.stderr
        ), result.stderr


def session(args, folder, split):
    folder.mkdir()
    exe, firmware = seam_firmware(folder)
    w = cop.Witness(
        folder,
        host_environment(
            args.binary,
            EMUCAP_REPO_ROOT=str(cop.ROOT),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_MEDNAFEN_FIRMWARE=str(firmware),
            EMUCAP_PORT=str(cop.free_port()),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("psx", exe)
        verify_launch(launch, args.binary)
        if split:
            initial = capture(w, folder, "reset_release", 1)
            reset = inspect(w, initial, launch)
            assert {r["kind"] for r in reset["rows"]} == {0, 1, 2, 3} and len(
                reset["rows"]
            ) > 32
            (folder / "reset.json").write_text(json.dumps(initial))
        else:
            w.call("step", dict(unit="frames", count=1))
        first = capture(w, folder, "next_frame_boundary", 1 if split else 2)
        before = inspect(w, first, launch)
        if split:
            ref = before["rows"][-1]
            assert (
                ref["kind"] == 0
                and ref["code"] == 8
                and ref["handler"] == before["pending"] == 0x80000080
            )
            assert before["last"]["ordinal"] + 1 == ref["next_cpu_ordinal"]
            save = folder / "handler.mcs"
            w.call("save_state", dict(path=str(save)))
            second = capture(w, folder, "next_frame_boundary", 1)
            following = inspect(w, second, launch)
            assert (
                following["first"]["pc"] == ref["handler"]
                and following["first"]["ordinal"] == ref["next_cpu_ordinal"]
            )
            start = next(e for e in event_stream([second]) if e["class"] == FENCE)
            w.call("load_state", dict(path=str(save)))
            assert cop.history(w)["count"] == 0
            replay = capture(w, folder, "next_frame_boundary", 1)
            restored = inspect(w, replay, launch)
            baseline = trace(
                [second],
                start["clock"]["tick"],
                start["payload"]["next_cpu_ordinal"],
                start["payload"]["count"],
            )
            assert baseline["digest"] == restored["digest"]
            assert (
                restored["first"]["pc"] == ref["handler"]
                and restored["first"]["ordinal"] == 0
            )
            refs = [first, second]
            extra = dict(
                reset=initial,
                restored=replay,
                save_sha256=file_digest(save),
                restore_digest=restored["digest"],
                terminal=ref,
            )
        else:
            refs = [first]
            extra = {}
        campaign(folder, refs)
        full = trace(refs)
        summary = dict(
            host=launch["host_build"],
            refs=refs,
            instructions=full["instructions"],
            transitions=len(full["rows"]),
            digest=full["digest"],
            **extra,
        )
        (folder / "result.json").write_text(json.dumps(summary, indent=2))
        return summary
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def record_vblank(call, cli, folder, status, origin, system, sample_count):
    w = call.__self__
    ref = capture(w, folder, origin, 1)
    result = trace([ref])
    assert [r["kind"] for r in result["rows"]] == [1, 3]
    ops = [e for e in event_stream([ref]) if e["class"] == CPU]
    (folder / "archive.json").write_text(json.dumps(ref, indent=2))
    return (
        dict(capture_id=Path(ref["bundle_path"]).name, instruction_records=len(ops)),
        None,
        None,
        ops,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    root = args.output
    root.mkdir(parents=True)
    a = session(args, root / "split", True)
    b = session(args, root / "whole", False)
    assert all(a[k] == b[k] for k in ("instructions", "transitions", "digest"))
    cli = args.bin / "emucap"
    comparison = json.loads(
        subprocess.check_output(
            [
                cli,
                "compare-instruction-campaigns",
                root / "split/campaign.ndjson",
                root / "whole/campaign.ndjson",
            ]
        )
    )
    for side in ("first", "second"):
        receipt = comparison[side]
        assert receipt["instruction_records"] == a["instructions"]
        counts = receipt["psx_exceptions"]
        assert counts["end_index"] - counts["first_index"] == a["transitions"]
    verify_handler_seam(cli, a["refs"])
    args.output = root / "vblank"
    vblank.run(args, record=record_vblank)
    for ref in (
        a["reset"],
        a["restored"],
        json.loads((args.output / "archive.json").read_text()),
    ):
        subprocess.run(
            [
                cli,
                "verify-instruction-trace",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
    print(
        a["instructions"], a["transitions"], a["digest"], comparison["dispatch_sha256"]
    )
