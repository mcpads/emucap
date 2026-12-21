#!/usr/bin/env python3
"""Restore one marked Neo Geo screen fence on two hosts and verify every M68000 dispatch."""

import argparse
import copy
from collections import Counter
from contextlib import contextmanager
import hashlib
import json
import os
import shutil
from pathlib import Path
import struct
import subprocess
import tempfile
import zipfile

from neogeo_recording import (
    BIOS,
    FENCE,
    OP,
    ROOT,
    Witness,
    free_port,
    reference_regions,
    verify_region_table,
)
from neogeo_sound_recording import disc_program

SAVE_FENCE = "neogeo_m68k_save_fence"
ROW = struct.Struct("<QQIHH18I")


def cli(args, *parts):
    return json.loads(subprocess.check_output([args.bin / "emucap", *map(str, parts)]))


def guest(w):
    # Native restore starts a fresh debugger epoch. Only guest state is compared.
    snapshot = w.call("get_state")
    return snapshot["M68K"], w.call("status")["frame"]


@contextmanager
def launch(args, folder):
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    for key in ("EMUCAP_NEOGEO_MAME_BIN", "MAME_BIN", "EMUCAP_MAME_RAW_BIN"):
        env.pop(key, None)
    env.pop("EMUCAP_NEOGEO_BRIDGE_BIN", None)
    if args.bin.resolve() != (ROOT / "target/release").resolve():
        env["EMUCAP_NEOGEO_BRIDGE_BIN"] = str(args.bin / "emucap-mame-neogeo-bridge")
    if args.binary:
        env["EMUCAP_NEOGEO_MAME_BIN"] = str(args.binary)
    if args.hash_dir:
        env["EMUCAP_NEOGEO_HASH_PATH"] = str(args.hash_dir)
    env[BIOS[args.system][0]] = str(args.bios)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    token = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call(
            "launch_plan", dict(system=args.system, content_path=str(args.content))
        )
        if plan.get("next_action", {}).get("kind") == "review_input":
            follow = plan["next_action"]["then_call"]
            plan = w.call(follow["tool"], follow["arguments"])
        assert plan["ready_to_launch"], plan
        token = w.call(
            "launch",
            {**plan["preferred_launcher"]["args"], "display": False, "sound": False},
        )
        source = Path(token["binary"]).resolve()
        assert (
            source == (args.binary or ROOT / "adapters/mame-neogeo/work/mame").resolve()
        )
        metadata = json.loads((source.parent / "emucap-mame-build.json").read_text())
        assert (
            metadata["wrapper_sha256"]
            == hashlib.sha256(source.read_bytes()).hexdigest()
        )
        with (source.parent / "mame.raw").open("rb") as raw:
            assert (
                metadata["binary_sha256"]
                == hashlib.file_digest(raw, "sha256").hexdigest()
            )
        status = w.call("status")
        host = status["emulator_identity"]["host_build"]
        assert host["binary_sha256"] == metadata["binary_sha256"]
        assert host["patchset_sha256"] == metadata["patchset_sha256"]
        if status["state"] != "frozen":
            w.call("pause")
        cap = status["recording_capability"]
        assert "external_save_alignment" in cap["origins"]
        assert {OP, SAVE_FENCE, FENCE} <= {c["id"] for c in cap["event_classes"]}
        table = verify_region_table(args, w.call("get_rom_info"))
        yield w, table
    finally:
        try:
            if token:
                w.call("stop", dict(launch_id=token["launch_id"]))
        finally:
            w.process.close()


def advance(w, target):
    status = w.call("status")
    while status["frame"] < target:
        count = min(
            target - status["frame"], status["execution_limits"]["frame"]["max_count"]
        )
        assert w.call("step", dict(unit="frames", count=count))["status"] == "completed"
        status = w.call("status")
    assert status["frame"] == target and status["state"] == "frozen"


def record(w, path, frames, declaration=None, reject=False, allow_partial=False):
    req = dict(
        frames=frames,
        origin="next_frame_boundary",
        output_root=str(path),
        event_classes=["frame_boundary", OP, FENCE, "frame_completed"],
        limits={"max_host_ms": 30000},
    )
    if declaration:
        req.update(save_start=declaration, origin="external_save_alignment")
        req["event_classes"][2] = SAVE_FENCE
    command = dict(
        operation="record_window",
        arguments=req,
        known_capability_revision=w.call("status")["capability_revision"],
    )
    if allow_partial:
        return w.call_result("debug", command)
    return w.call("debug", command, error=reject)


def verify_window(args, ref, images, digest, declaration=None):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    path = Path(ref["bundle_path"])
    proof = cli(
        args,
        "verify-instruction-trace",
        path,
        "--manifest-sha256",
        ref["manifest_sha256"],
    )
    assert proof["producer_coverage"]["status"] == "native_ordinals"
    source = Counter()
    first = None
    count = 0
    fences = []
    for part in sorted((path / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                event = json.loads(line)
                p = event["payload"]
                if event["class"] in (FENCE, SAVE_FENCE):
                    assert event["class"] == (SAVE_FENCE if declaration else FENCE)
                    if declaration:
                        assert p["save_sha256"] == declaration["sha256"]
                    fences.append(
                        (p["ordinal"], event["clock"]["tick"], p["epoch"], p["closing"])
                    )
                elif event["class"] == OP:
                    ordinal, tick = p["ordinal"], event["clock"]["tick"]
                    assert event["clock"]["domain"] == "mame.device_execute"
                    assert (
                        ordinal == fences[0][0] + count and p["epoch"] == fences[0][2]
                    )
                    registers = [
                        p[f"{bank}{i}"] for bank in ("d", "a") for i in range(8)
                    ]
                    raw = ROW.pack(
                        ordinal,
                        tick,
                        p["pc"],
                        p["opcode"],
                        p["sr"],
                        *registers,
                        p["usp"],
                        p["ssp"],
                    )
                    if first is None:
                        first = raw.hex()
                    digest.update(
                        raw[8:]
                    )  # The uninterrupted source launch has its own absolute ordinal.
                    for start, data, order, label in images:
                        pos = p["pc"] - start
                        if 0 <= pos <= len(data) - 2:
                            assert p["opcode"] == int.from_bytes(
                                data[pos : pos + 2], order
                            ), (label, p)
                            source[label] += 1
                            break
                    count += 1
    assert len(fences) == 2 and not fences[0][3] and fences[1][3]
    assert (
        fences[0][2] == fences[1][2]
        and fences[1][0] - fences[0][0] == count == proof["instruction_records"]
    )
    if declaration:
        marker = declaration["alignment"]
        assert first == marker["first_row_le"] and fences[0][:2] == (
            0,
            marker["opening_tick"],
        )
    assert sum(source.values()) > 0
    return dict(
        count=count,
        opcodes_by_image=dict(source),
        first_row_le=first,
        fences=fences,
        manifest_sha256=ref["manifest_sha256"],
    )


def index(args, work, refs):
    index_path = work / "campaign.jsonl"
    scopes = [
        json.loads((Path(r["bundle_path"]) / "manifest.json").read_text())["scope"]
        for r in refs
    ]
    entries = [
        dict(
            origin=scopes[0]["origin"],
            f_start=scopes[0]["f_start"],
            f_end=scopes[-1]["f_end"],
        )
    ]
    entries.extend({k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in refs)
    index_path.write_text("".join(json.dumps(row) + "\n" for row in entries))
    return index_path, cli(args, "verify-instruction-campaign", index_path)


def execute(args, tmp):
    images = [
        (addr, data, "little", name) for addr, data, name in reference_regions(args)
    ]
    if args.data_track:
        assert args.system == "neogeo_cd"
        assert (
            "MAIN_PRG.PRG,0,000000"
            in disc_program(args.data_track, "IPL.TXT").decode("ascii").splitlines()
        )
        images.append(
            (0, disc_program(args.data_track, "MAIN_PRG.PRG"), "big", "cd_main_prg")
        )
    path = tmp / "marked.sta"
    normal = tmp / "ordinary.sta"
    wdir = tmp / "basis"
    with launch(args, wdir) as (w, table):
        advance(w, args.start_frame)
        before = guest(w)
        w.call("save_state", dict(path=str(normal)))
        with normal.open("rb") as f:
            assert f.read(8) == b"MAMESAVE"
        w.call("save_state", dict(path=str(path), mark_external_origin=True))
        assert guest(w) == before
        declaration = cli(args, "inspect-neogeo-save", path)
        marker = declaration["alignment"]
        assert declaration["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        assert (
            declaration["bytes"] == path.stat().st_size
            and declaration["alignment_frames"] == 0
        )
        assert (
            marker["saved_frame"] == args.start_frame
            and marker["loaded_rom_regions_sha256"] == table["canonical_sha256"]
        )
        assert (
            marker["firmware_manifest_sha256"]
            == hashlib.sha256(args.bios.read_bytes()).hexdigest()
        )
        baseline_hash = hashlib.sha256()
        baseline = verify_window(args, record(w, wdir, 2), images, baseline_hash)
        assert (
            bytes.fromhex(baseline["first_row_le"])[8:]
            == bytes.fromhex(marker["first_row_le"])[8:]
        )
        w.call("load_state", dict(path=str(normal)))
        assert guest(w) == before

    # Change only D0 in the marked preview. The ordinary native state bytes, PC,
    # opcode, and tick are intact, and the inspector calculates a fresh file digest.
    data = path.read_bytes()
    marker_len = int.from_bytes(data[8:12], "little")
    assert data[:8] == b"NGM68K01" and json.loads(data[12 : 12 + marker_len]) == marker
    native_state = data[12 + marker_len :]
    assert hashlib.sha256(native_state).hexdigest() == marker["state_sha256"]
    forged = tmp / "wrong-d0.sta"
    row = bytearray.fromhex(marker["first_row_le"])
    row[24] ^= 1
    replacement = json.dumps(
        dict(marker, first_row_le=row.hex()), separators=(",", ":")
    ).encode()
    forged.write_bytes(
        data[:8] + struct.pack("<I", len(replacement)) + replacement + native_state
    )
    bad_decl = cli(args, "inspect-neogeo-save", forged)
    assert (
        bad_decl["sha256"] != declaration["sha256"]
        and bad_decl["alignment"]["first_row_le"] == row.hex()
    )
    summaries, indexes = [], []
    for label, parts in (("split", (1, 1)), ("whole", (2,))):
        folder = tmp / label
        with launch(args, folder) as (w, actual):
            assert actual == table
            if label == "split":
                stopped = guest(w)
                for key, replacement in (
                    ("content_sha256", "1" * 64),
                    ("loaded_rom_regions_sha256", "2" * 64),
                    ("saved_frame", marker["saved_frame"] + 1),
                    (
                        "first_row_le",
                        marker["first_row_le"][:40]
                        + bytes([bytes.fromhex(marker["first_row_le"])[20] ^ 1]).hex()
                        + marker["first_row_le"][42:],
                    ),
                ):
                    bad = dict(declaration, alignment={**marker, key: replacement})
                    record(w, folder, 1, bad, reject=True)
                    assert guest(w) == stopped, key
                record(w, folder, 1, dict(declaration, sha256="0" * 64), reject=True)
                assert guest(w) == stopped
                w.call(
                    "load_state",
                    dict(path=str(path), expected_sha256=declaration["sha256"]),
                )
                assert guest(w) == before
                w.call("step", dict(unit="frames", count=1))
            refs, windows = [], []
            digest = hashlib.sha256()
            for i, n in enumerate(parts):
                decl = declaration if i == 0 else None
                ref = record(w, folder, n, decl)
                windows.append(verify_window(args, ref, images, digest, decl))
                refs.append(ref)
                assert w.call("status")["state"] == "frozen"
            ipath, proof = index(args, folder, refs)
            indexes.append(ipath)
            assert (
                proof["f_start"] == marker["saved_frame"]
                and proof["f_end"] == marker["saved_frame"] + 2
            )
            assert digest.digest() == baseline_hash.digest()
            if len(windows) == 2:
                assert windows[0]["fences"][1][:3] == windows[1]["fences"][0][:3]
            summaries.append(dict(guest_sha256=digest.hexdigest(), windows=windows))
            if label == "split":
                reply, failed = record(w, folder, 1, bad_decl, allow_partial=True)
                if failed:
                    assert any(
                        term in json.dumps(reply).lower()
                        for term in ("dispatch", "witness", "preview", "marker")
                    ), reply
                else:
                    assert reply["integrity"] != "complete", reply
                    invalid = subprocess.run(
                        [
                            args.bin / "emucap",
                            "verify-instruction-trace",
                            reply["bundle_path"],
                            "--manifest-sha256",
                            reply["manifest_sha256"],
                        ],
                        capture_output=True,
                    )
                    assert invalid.returncode, reply
                assert w.call("status")["state"] == "frozen"
                summaries[-1]["resealed_wrong_d0"] = (
                    "refused" if failed else reply["integrity"]
                )
    # Repack only the ZIP comment. The arcade software name and every loaded ROM
    # region still match, while the byte identity of the mounted file differs.
    wrong_args = copy.copy(args)
    if args.other_content:
        wrong_args.content = args.other_content
    elif args.system != "neogeo_cd":
        other = tmp / "other-content"
        other.mkdir()
        wrong_args.content = other / args.content.name
        shutil.copyfile(args.content, wrong_args.content)
        with zipfile.ZipFile(wrong_args.content, "a") as z:
            z.comment = hashlib.sha256(z.comment).hexdigest().encode()
    else:
        raise ValueError(
            "pass --other-content with a second reviewed CUE for the CD identity control"
        )
    assert (
        hashlib.sha256(wrong_args.content.read_bytes()).digest()
        != hashlib.sha256(args.content.read_bytes()).digest()
    )
    foreign = tmp / "foreign"
    with launch(wrong_args, foreign) as (w, alternate):
        if not args.other_content:
            assert alternate == table
        old = guest(w)
        rejected = record(w, foreign, 1, declaration, reject=True)
        assert guest(w) == old
        detail = json.dumps(rejected).lower()
        assert any(
            term in detail
            for term in ("content", "runtime", "identity", "media", "cartridge")
        ), rejected
    comparison = cli(args, "compare-instruction-campaigns", *indexes)
    return dict(
        system=args.system,
        marker=marker,
        save_sha256=declaration["sha256"],
        baseline=baseline,
        restored=summaries,
        comparison=comparison,
        other_media_rejection=rejected,
        other_loaded_regions_sha256=alternate["canonical_sha256"],
    )


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--system", choices=BIOS, required=True)
    for name in ("bios", "content", "output"):
        ap.add_argument("--" + name, type=Path, required=True)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    for name in ("binary", "hash-dir", "data-track", "other-content", "scratch"):
        ap.add_argument("--" + name, type=Path)
    ap.add_argument("--start-frame", type=int, required=True)
    args = ap.parse_args()
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(
        prefix="neogeo-save-", dir=args.scratch
    ) as scratch:
        result = execute(args, Path(scratch))
        (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
