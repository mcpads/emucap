#!/usr/bin/env python3
"""Calibrate a settled VI state on a separate interpreter launch, then verify two independent archives."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from record_window import (
    BLOCK,
    DOMAIN,
    FENCE,
    ROOT,
    Witness,
    cli_json,
    file_word,
    free_port,
    gc_dol_word,
    staged_identity,
)

SAVED_FENCE = "dolphin_ppc_save_fence"


@contextmanager
def launch(args, folder, controlled=False, recording=True):
    folder.mkdir()
    # Dolphin protects the staged disc and private Sys files against writes.
    # TemporaryDirectory handles those attributes on Windows. Close this
    # generation before removing its home, leaving the shared saves and
    # published archives in the parent available to the next interpreter.
    with tempfile.TemporaryDirectory(prefix="home-", dir=folder) as home:
        with _session(args, folder, home, controlled, recording) as result:
            yield result


@contextmanager
def _session(args, folder, home, controlled, recording):
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=home,
        EMUCAP_PORT=str(free_port()),
    )
    for key in (
        "EMUCAP_DOLPHIN_CONFIG_DIR",
        "EMUCAP_DOLPHIN_RECORDING",
        "EMUCAP_DOLPHIN_HEADLESS_BIN",
    ):
        env.pop(key, None)
    # The producer, calibrator and replay hosts share one temporary save
    # directory. Each launch has a separate home underneath it.
    env.setdefault("EMUCAP_EXPORT_ROOT", str(folder.parent.resolve()))
    env.setdefault("EMUCAP_MEMORY_IMPORT_ROOT", str(folder.parent.resolve()))
    if args.native:
        env["EMUCAP_DOLPHIN_HEADLESS_BIN"] = str(args.native)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        opts = dict(
            content_path=str(args.content),
            system=args.system,
            sound=False,
            display=False,
        )
        if recording:
            opts["execution_profile"] = "instruction_recording"
        if controlled:
            opts["start_frozen"] = True
        session = w.call("launch", opts)
        assert session["launched"]
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        status = w.call("status")
        assert status["contracts"]["state"] == "validated"
        cap = status.get("recording_capability") or {}
        ids = {c["id"] for c in cap.get("event_classes", [])}
        if recording:
            assert {FENCE, SAVED_FENCE, BLOCK} <= ids
            assert "external_save_alignment" in cap["origins"]
        else:
            assert SAVED_FENCE not in ids
        yield w, session
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()


def coordinate(w):
    return w.call("status")["frame"], w.call("get_state")


def debug(w, operation, args, *, fail=False):
    return w.call(
        "debug",
        dict(
            operation=operation,
            arguments=args,
            known_capability_revision=w.call("status")["capability_revision"],
        ),
        error=fail,
    )


def calibrate(w, pending, final, *, fail=False):
    return debug(
        w,
        "calibrate_saved_dispatch",
        dict(path=str(pending), output_path=str(final)),
        fail=fail,
    )


def capture(w, folder, fields, decl=None, fail=False):
    opts = dict(
        origin="next_frame_boundary",
        frames=fields,
        output_root=str(folder),
        limits={"max_host_ms": 120000},
        event_classes=["frame_boundary", BLOCK, FENCE, "frame_completed"],
    )
    if decl:
        opts.update(origin="external_save_alignment", save_start=decl)
        opts["event_classes"][2] = SAVED_FENCE
    return debug(w, "record_window", opts, fail=fail)


def packet(path, magic):
    raw = path.read_bytes()
    assert raw[:8] == magic
    (size,) = struct.unpack_from("<I", raw, 8)
    marker = json.loads(raw[12 : 12 + size])
    state = raw[12 + size :]
    assert hashlib.sha256(state).hexdigest() == marker["state_sha256"]
    return marker, state


def write_packet(path, marker, state, magic=b"DLPPCS01"):
    marker = json.dumps(marker, separators=(",", ":")).encode()
    path.write_bytes(magic + struct.pack("<I", len(marker)) + marker + state)


def scan(ref, saved=None):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    folder = Path(ref["bundle_path"])
    man = json.loads((folder / "manifest.json").read_text())
    assert (
        man["terminal"]["final_execution_state"] == "frozen"
        and man["cleanup"]["hooks"] == "released"
    )
    first = None
    seals = []
    fields = {}
    count = 0
    for part in sorted((folder / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                event = json.loads(line)
                p, t, frame = event["payload"], event["clock"]["tick"], event["frame"]
                if event["class"] in (SAVED_FENCE, FENCE):
                    assert event["class"] == (SAVED_FENCE if saved else FENCE)
                    if saved:
                        assert p["save_sha256"] == saved["sha256"]
                    seals.append((p["ordinal"], t, p["epoch"], p["closing"]))
                elif event["class"] == BLOCK:
                    data = bytes.fromhex(p["block_hex"])
                    magic, cells, n, ordinal, tick = struct.unpack_from("<4sHHQQ", data)
                    assert (magic, cells, n, tick) == (b"EIB1", 237, p["rows"], t)
                    assert (
                        ordinal == p["ordinal"] == seals[0][0] + count
                        and event["clock"]["domain"] == DOMAIN
                    )
                    if first is None:
                        first = (tick, data[24 : 24 + 237 * 4].hex())
                    digest = fields.setdefault(frame, hashlib.sha256())
                    # Native EIB1 restarts with a complete row. Only each block's opening
                    # ordinal changes between the source and restore epochs.
                    digest.update(data[:8])
                    digest.update(data[16:])
                    count += n
    assert len(seals) == 2 and not seals[0][3] and seals[1][3]
    assert seals[0][2] == seals[1][2] and seals[1][0] - seals[0][0] == count
    if saved:
        m = saved["alignment"]
        assert (first, seals[0][:2]) == (
            (m["first_tick"], m["first_cells_le"]),
            (0, m["opening_tick"]),
        )
    return dict(
        first=first,
        fields={str(k): v.hexdigest() for k, v in fields.items()},
        seals=seals,
        count=count,
        sha256=ref["manifest_sha256"],
        scope=man["scope"],
        runtime=man["runtime"],
    )


def index(folder, refs, windows):
    entries = [
        dict(
            origin=windows[0]["scope"]["origin"],
            f_start=windows[0]["scope"]["f_start"],
            f_end=windows[-1]["scope"]["f_end"],
        )
    ]
    entries.extend({k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in refs)
    path = folder / "campaign.jsonl"
    path.write_text("".join(json.dumps(i) + "\n" for i in entries))
    return path


def check(args, work):
    cli = args.bin / "emucap"
    pending, final = work / "pending.bin", work / "calibrated.bin"
    source = work / "source"
    with launch(args, source, controlled=not args.disc) as (w, session):
        identity = staged_identity(session, args.content)
        w.speed({"mode": "unlimited"})
        if not args.disc:
            # Direct HLE initialization starts before even the first PPC fetch.
            status = w.call("status")
            assert status["launch_start"]["controlled"]
            pre_vi = work / "no-field.bin"
            early = w.call(
                "save_state",
                dict(path=str(pre_vi), mark_external_origin=True),
                error=True,
            )
            assert "field" in json.dumps(early).lower() and not pre_vi.exists()
        if args.warmup:
            step = w.call("step", dict(unit="frames", count=args.warmup))
            assert step["status"] == "completed", step
        # Ordinary frame stepping and uninterrupted recording have distinct VI park markers.
        # A successful native recording supplies a park accepted by both operations.
        aligned = capture(w, source, 1)
        assert aligned["integrity"] == "complete", aligned
        shutil.rmtree(aligned["bundle_path"])
        original = coordinate(w)
        available = w.call("status")["recording_capability"]["event_classes"]
        with_acl = any(c["id"] == "dolphin_wii_acl_publication" for c in available)
        pending_magic = b"DLPPCP02" if with_acl else b"DLPPCP01"
        final_magic = b"DLPPCS02" if with_acl else b"DLPPCS01"
        marked = w.call(
            "save_state", dict(path=str(pending), mark_external_origin=True)
        )
        assert (
            marked["state"] == "frozen"
            and pending.exists()
            and coordinate(w) == original
        )
        pm, native = packet(pending, pending_magic)
        assert (
            pm["source_launch_id"] == session["launch_id"]
            and pm["saved_frame"] == original[0]
        )
        assert all(pm[k] == v for k, v in identity.items())
        same = calibrate(w, pending, final, fail=True)
        assert not final.exists() and coordinate(w) == original
        changed_source = work / "edited-source.bin"
        write_packet(
            changed_source,
            {**pm, "source_launch_id": "launch-other"},
            native,
            pending_magic,
        )
        calibrate(w, changed_source, final, fail=True)
        assert not final.exists() and coordinate(w) == original
        rejected = subprocess.run(
            [cli, "inspect-dolphin-save", pending], capture_output=True
        )
        assert rejected.returncode
        baseline = scan(capture(w, source, 1))
        assert (
            baseline["first"] is not None
            and baseline["scope"]["f_start"] == original[0]
        )
    # Discard the bulky source archive before recording the two independent restores.
    shutil.rmtree(source)
    with launch(args, work / "calibrator") as (w, other):
        assert session["launch_id"] != other["launch_id"]
        input_hash = hashlib.sha256(pending.read_bytes()).hexdigest()
        initial = coordinate(w)
        calibrate(w, pending, pending, fail=True)
        occupied = work / "occupied"
        occupied.write_bytes(b"untouched")
        calibrate(w, pending, occupied, fail=True)
        assert occupied.read_bytes() == b"untouched" and coordinate(w) == initial
        edited = work / "edited-native.bin"
        write_packet(edited, pm, native[:-1] + bytes([native[-1] ^ 1]), pending_magic)
        calibrate(w, edited, final, fail=True)
        assert not final.exists() and coordinate(w) == initial
        ready = calibrate(w, pending, final)
        assert (
            ready["status"] == "calibrated"
            and ready["state"] == "frozen"
            and ready["final_frame"] == pm["saved_frame"] + 1
        )
        assert hashlib.sha256(pending.read_bytes()).hexdigest() == input_hash
        calibrate(w, final, work / "twice", fail=True)
        assert not (work / "twice").exists()
    declaration = cli_json(cli, "inspect-dolphin-save", final)
    marker, raw = packet(final, final_magic)
    assert (
        raw == native
        and declaration["alignment"] == marker
        and declaration["alignment_frames"] == 0
    )
    assert (marker["first_tick"], marker["first_cells_le"]) == baseline["first"]
    assert all(marker[k] == v for k, v in identity.items())
    pc, opcode = struct.unpack_from("<II", bytes.fromhex(marker["first_cells_le"]))
    media_word = None
    if not args.disc:
        assert file_word(args.content, pc) == opcode
        media_word = dict(pc=pc, opcode=opcode)
    elif args.system == "gamecube":
        mapped = gc_dol_word(args.content, pc)
        if mapped:
            assert mapped[1] == opcode
            media_word = dict(offset=mapped[0], pc=pc, opcode=opcode)
    bad = work / "wrong-r3.bin"
    cells = bytearray.fromhex(marker["first_cells_le"])
    cells[4 * (12 + 3)] ^= 1
    write_packet(bad, dict(marker, first_cells_le=cells.hex()), native, final_magic)
    forged = cli_json(cli, "inspect-dolphin-save", bad)
    assert forged["sha256"] != declaration["sha256"]
    indexes = []
    measured = []
    relocated = work / "moved.bin"
    final.rename(relocated)
    moved = cli_json(cli, "inspect-dolphin-save", relocated)
    assert (
        moved["sha256"] == declaration["sha256"]
        and moved["path"] != declaration["path"]
    )
    for name, parts in (("split", (1, 1)), ("whole", (2,))):
        folder = work / name
        with launch(args, folder) as (w, s):
            if name == "split":
                initial = coordinate(w)
                capture(w, folder, 1, {**moved, "sha256": "0" * 64}, fail=True)
                capture(
                    w,
                    folder,
                    1,
                    {**moved, "alignment": {**marker, "content_sha256": "1" * 64}},
                    fail=True,
                )
                assert coordinate(w) == initial
            refs = []
            windows = []
            for i, n in enumerate(parts):
                decl = moved if i == 0 else None
                r = capture(w, folder, n, decl)
                v = scan(r, decl)
                refs.append(r)
                windows.append(v)
            assert windows[0]["first"] == baseline["first"]
            for k, v in baseline["fields"].items():
                assert windows[0]["fields"][k] == v
            if name == "split":
                assert windows[0]["seals"][1][:3] == windows[1]["seals"][0][:3]
                # The forged coordinate is internally rehashed, only actual first-row verification can reject it.
                opts = dict(
                    frames=1,
                    origin="external_save_alignment",
                    save_start=forged,
                    event_classes=[
                        "frame_boundary",
                        BLOCK,
                        SAVED_FENCE,
                        "frame_completed",
                    ],
                    output_root=str(folder),
                    limits={"max_host_ms": 120000},
                )
                invalid, failed = w.call_result(
                    "debug",
                    dict(
                        operation="record_window",
                        arguments=opts,
                        known_capability_revision=w.call("status")[
                            "capability_revision"
                        ],
                    ),
                )
                if failed:
                    assert any(
                        x in json.dumps(invalid).lower()
                        for x in ("dispatch", "saved", "boundary", "witness")
                    ), invalid
                else:
                    assert invalid["integrity"] != "complete", invalid
                    assert subprocess.run(
                        [
                            cli,
                            "verify-instruction-trace",
                            invalid["bundle_path"],
                            "--manifest-sha256",
                            invalid["manifest_sha256"],
                        ],
                        capture_output=True,
                    ).returncode
                assert w.call("status")["state"] == "frozen"
            indexes.append(index(folder, refs, windows))
            measured.append(windows)
    comparison = cli_json(cli, "compare-instruction-campaigns", *indexes)
    assert (
        comparison["first"]["runtime"]["launch_id"]
        != comparison["second"]["runtime"]["launch_id"]
    )
    if not args.disc:
        with launch(args, work / "ordinary", recording=False) as (ordinary, _):
            unsupported = work / "ordinary.bin"
            plain = ordinary.call(
                "save_state",
                dict(path=str(unsupported), mark_external_origin=True),
                error=True,
            )
            assert not unsupported.exists() and plain
    return dict(
        system=args.system,
        media=args.content.name,
        source=identity,
        calibration=ready,
        saved_sha256=declaration["sha256"],
        original_same_launch_refusal=same,
        first_pc=pc,
        first_opcode=opcode,
        first_cells_sha256=hashlib.sha256(
            bytes.fromhex(marker["first_cells_le"])
        ).hexdigest(),
        media_word=media_word,
        fields=[
            [dict(count=v["count"], seals=v["seals"], manifest=v["sha256"]) for v in a]
            for a in measured
        ],
        guest_dispatch_sha256=comparison["dispatch_sha256"],
        runtime=comparison["first"]["runtime"],
    )


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--system", choices=("gamecube", "wii"), required=True)
    for key in ("content", "output"):
        ap.add_argument("--" + key, type=Path, required=True)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    ap.add_argument("--repo", type=Path, default=ROOT)
    ap.add_argument("--native", type=Path)
    ap.add_argument("--scratch", type=Path)
    ap.add_argument("--warmup", type=int, default=120)
    ap.add_argument("--disc", action="store_true")
    args = ap.parse_args()
    for k, v in vars(args).items():
        if isinstance(v, Path):
            setattr(args, k, v.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(
        prefix="dolphin-save-live-", dir=args.scratch
    ) as tmp:
        result = check(args, Path(tmp))
        (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
