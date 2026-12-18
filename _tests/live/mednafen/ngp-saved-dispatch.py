"""Verify NGP CPU- and frame-origin external saves, first fetches and partial-frame input."""

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

from host_identity import ROOT, file_digest, host_environment, verify_launch

shadow = importlib.import_module("ngp-input-shadow")
SAVE = "ngp_save_instruction_fence"


@contextmanager
def launch(args, folder, rom, *, import_root=None):
    folder.mkdir()
    w = shadow.Witness(
        folder,
        host_environment(
            args.binary,
            import_root=import_root,
            EMUCAP_PORT=str(shadow.free_port()),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        args.bin / "emucap-mcp",
    )
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system="ngp",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        try:
            verify_launch(session, args.binary)
            yield w, session
        finally:
            w.call("stop", dict(launch_id=session["launch_id"]))
    finally:
        w.process.close()


def debug(w, op, **params):
    return w.call(
        "debug",
        dict(
            known_capability_revision=w.call("status")["capability_revision"],
            operation=op,
            arguments=params,
        ),
    )


def check_rejected(args, path, rom, reason):
    r = subprocess.run(
        [args.bin / "emucap", "inspect-ngp-save", path, "--rom", rom],
        capture_output=True,
        text=True,
    )
    assert r.returncode and reason in r.stderr, r.stderr


def source(args, root, rom, phase):
    path = root / "source" / "external.mcs"
    with launch(args, root / "source", rom) as (w, _):
        debug(w, "set_input", buttons=["a", "left"])
        w.call(
            "step",
            dict(
                unit="instructions" if phase == "cpu" else "frames",
                count=9 if phase == "cpu" else 1,
            ),
        )
        before = w.call("get_state")
        w.call("save_state", dict(path=str(path)))
        after = w.call("get_state")
        assert (
            before["state"] == after["state"]
            and before["processor_observation"] == after["processor_observation"]
        )
    parked = shadow.cli(args, "inspect-ngp-save", path, "--rom", rom)
    assert (
        parked["source_phase"] == phase
        and parked["source_clock_tick"]
        == before["processor_observation"]["clock"]["value"]
    )
    assert parked["content_sha256"] == file_digest(rom) and parked[
        "save_sha256"
    ] == file_digest(path)
    assert (parked["pad"], parked["input_ram"]) == (0x14, 0xA5), parked
    with launch(args, root / "calibrate", rom) as (w, _):
        w.call("load_state", dict(path=str(path)))
        assert "restored_first_dispatch" not in w.call("get_state")
        debug(w, "set_input", buttons=["b", "option"])
        w.call("step", dict(unit="instructions", count=1))
        observed = w.call("get_state")["restored_first_dispatch"]
        first = observed["alignment"]
        assert observed["ordinal"] == first["clock_tick"] == 0
        for k in [
            "pc",
            "sr",
            "f_dash",
            "index",
            "banks",
            "source_phase",
            "source_clock_tick",
            "source_frame",
            "save_sha256",
            "save_bytes",
            "content_sha256",
            "content_md5",
        ]:
            assert first[k] == parked[k], (k, first[k], parked[k])
        assert first["opcode"] == rom.read_bytes()[first["pc"] - 0x200000]
        assert (first["pad"], first["input_ram"]) == (
            (0x14, 0xA5) if phase == "cpu" else (0x60, 0x60)
        )
    return dict(
        path=str(path),
        sha256=file_digest(path),
        bytes=path.stat().st_size,
        alignment=first,
        alignment_frames=0,
    )


def options(root, start, movie, frames):
    classes = [
        SAVE if start and c == "ngp_instruction_fence" else c for c in shadow.CLASSES
    ]
    opts = dict(
        origin="external_save_alignment" if start else "next_frame_boundary",
        frames=frames,
        output_root=str(root),
        input_path=str(movie),
        event_classes=classes,
    )
    if start:
        opts["save_start"] = start
    return opts


def campaign(args, folder, rom, start, lengths):
    refs = []
    keys = [
        "a,left" if start["alignment"]["source_phase"] == "cpu" else "b,option",
        "right",
    ]
    offset = 0
    with launch(args, folder, rom, import_root=folder.parent) as (w, session):
        for length in lengths:
            movie = folder / f"keys-{offset}.movie"
            movie.write_text(
                "".join(
                    f"{i}:{key}\n"
                    for i, key in enumerate(keys[offset : offset + length])
                )
            )
            bundle, ref, receipt = shadow.record(
                args,
                w,
                session,
                options(folder, None if offset else start, movie, length),
            )
            if not refs:
                assert (
                    receipt["origin"] == "external_save_alignment"
                    and receipt["save_start"]["alignment"] == start["alignment"]
                )
            refs.append(ref)
            n = receipt["ngp_input"]
            partial = offset == 0 and start["alignment"]["source_phase"] == "cpu"
            assert n["closing"]["samples"] - n["opening"]["samples"] == length - int(
                partial
            )
            if length == 1 and partial:
                assert n["reads_differing_from_sample"] == n["closing"]["reads"] > 1000
            raw = bytes.fromhex(
                w.call("read_memory", dict(memory_type="ram", address=0x200, length=8))[
                    "hex"
                ]
            )
            value = (0xA5 if partial else 0x60) if not offset and length == 1 else 8
            assert raw == bytes([0x14, value, 0x1B, value, 0x1B, value, 1, 0x20]), (
                raw.hex()
            )
            offset += length
    begin = json.loads((Path(refs[0]["bundle_path"]) / "manifest.json").read_bytes())[
        "scope"
    ]["f_start"]
    index = folder / "index.ndjson"
    index.write_text(
        "".join(
            json.dumps(v) + "\n"
            for v in [
                dict(
                    origin="external_save_alignment",
                    f_start=begin,
                    f_end=begin + offset,
                ),
                *refs,
            ]
        )
    )
    return index


def reject_changed_fence(args, index):
    ref = json.loads(index.read_text().splitlines()[1])
    bundle = Path(ref["bundle_path"])
    manifest = bundle / "manifest.json"
    original = manifest.read_bytes()
    m = json.loads(original)
    member = next(v for v in m["members"] if v["role"] == "events")
    events = bundle / member["path"]
    with events.open("r+b") as f:
        f.readline()
        start = f.tell()
        line = f.readline()
        row = json.loads(line)
        assert row["class"] == SAVE and not row["payload"]["closing"]
        row["payload"]["first_input_ram"] ^= 1
        changed = json.dumps(row, separators=(",", ":")).encode() + b"\n"
        assert len(line) == len(changed)
        f.seek(start)
        f.write(changed)
    member["sha256"] = file_digest(events)
    manifest.write_text(json.dumps(m, separators=(",", ":")))
    proc = subprocess.run(
        [
            args.bin / "emucap",
            "verify-instruction-trace",
            bundle,
            "--manifest-sha256",
            file_digest(manifest),
        ],
        capture_output=True,
        text=True,
    )
    assert proc.returncode and "save" in proc.stderr.lower(), proc.stderr
    with events.open("r+b") as f:
        f.seek(start)
        f.write(line)
    manifest.write_bytes(original)


def negatives(args, root, rom, start):
    save = Path(start["path"])
    data = bytearray(save.read_bytes())
    end = int.from_bytes(data[20:24], "little") & 0x7FFFFFFF
    data[end : end + 8] = b"ECHNGFRM"
    data[-32:] = hashlib.sha256(data[:-32]).digest()
    mismatch = root / "wrong-phase.mcs"
    mismatch.write_bytes(data)
    check_rejected(args, mismatch, rom, "frame activity")
    data = save.read_bytes()
    legacy = root / "legacy.mcs"
    legacy.write_bytes(data[:end])
    check_rejected(args, legacy, rom, "missing NGP save origin")
    other = root / "other.ngc"
    modified = bytearray(rom.read_bytes())
    modified[-1] ^= 1
    other.write_bytes(modified)
    check_rejected(args, save, other, "digest differs")
    with launch(args, root / "negative", rom) as (w, session):
        w.call("load_state", dict(path=str(legacy)))
        w.call("step", dict(unit="instructions", count=1))
        assert "restored_first_dispatch" not in w.call("get_state")
    recording = root / "negative-recording"
    with launch(args, recording, rom, import_root=root) as (w, session):
        movie = recording / "keys.movie"
        movie.write_text("0:a,left\n")
        movie.write_text("0:option\n")
        before = w.call("get_state")
        reply, failed = w.call_result(
            "debug",
            dict(
                known_capability_revision=w.call("status")["capability_revision"],
                operation="record_window",
                arguments=options(recording, start, movie, 1),
            ),
        )
        assert failed and "first NGP movie row" in str(reply), reply
        after = w.call("get_state")
        assert (
            before["processor_observation"] == after["processor_observation"]
            and before["state"] == after["state"]
        )
        movie.write_text("0:a,left\n")
        wrong = dict(
            start,
            alignment=dict(start["alignment"], opcode=start["alignment"]["opcode"] ^ 1),
        )
        rec = debug(w, "record_window", **options(recording, wrong, movie, 1))
        assert rec["integrity"] == "unverifiable", rec
        m = json.loads((Path(rec["bundle_path"]) / "manifest.json").read_bytes())
        assert "first restored NGP opcode" in m["terminal"]["reason"], m["terminal"]
        shadow.record(args, w, session, options(recording, start, movie, 1))


def first_from_input_ram(args, folder):
    rom = folder / "ram-entry.ngc"
    shadow.cartridge(rom, 16)
    image = bytearray(rom.read_bytes())
    # Write NOP, JR T -2 to the input byte and its neighbors, then jump to NOP.
    code = bytes.fromhex("f1 826f 00 00  f1 836f 00 68  f1 846f 00 fe  1b 826f00")
    image[0x100 : 0x100 + len(code)] = code
    rom.write_bytes(image)
    save = folder / "ram-source" / "ram.mcs"
    with launch(args, folder / "ram-source", rom) as (w, _):
        debug(w, "set_input", buttons=["a", "left"])
        w.call("step", dict(unit="instructions", count=4))
        w.call("save_state", dict(path=str(save)))
    parked = shadow.cli(args, "inspect-ngp-save", save, "--rom", rom)
    assert (parked["pc"], parked["pad"], parked["ram_opcode"]) == (0x6F82, 0x14, 0)
    with launch(args, folder / "ram-restored", rom) as (w, session):
        w.call("load_state", dict(path=str(save)))
        w.call("step", dict(unit="instructions", count=1))
        first = w.call("get_state")["restored_first_dispatch"]["alignment"]
        assert (first["pc"], first["opcode"], first["input_ram"]) == (0x6F82, 0, 0)
        start = dict(
            path=str(save),
            sha256=file_digest(save),
            bytes=save.stat().st_size,
            alignment=first,
            alignment_frames=0,
        )
    recording = folder / "ram-recording"
    with launch(args, recording, rom, import_root=folder) as (w, session):
        movie = recording / "ram.movie"
        movie.write_text("0:a,left\n")
        _, _, receipt = shadow.record(
            args, w, session, options(recording, start, movie, 1)
        )
        close = receipt["ngp_input"]["closing"]
        assert (
            close["samples"] == close["reads"] == 0
            and receipt["instruction_records"] > 0
        )


def run(args):
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        first_from_input_ram(args, folder)
        for ext, mode in [("ngc", 16), ("ngp", 0)]:
            rom = folder / ("input." + ext)
            shadow.cartridge(rom, mode)
            for phase in ["cpu", "frame"]:
                root = folder / (ext + "-" + phase)
                root.mkdir()
                start = source(args, root, rom, phase)
                split = campaign(args, root / "split", rom, start, [1, 1])
                whole = campaign(args, root / "whole", rom, start, [2])
                shadow.cli(args, "compare-instruction-campaigns", split, whole)
                proof = shadow.cli(args, "verify-instruction-campaign", whole)
                print(
                    ext,
                    phase,
                    proof["instruction_records"],
                    proof["ngp_input"],
                    flush=True,
                )
                if phase == "cpu" and mode:
                    reject_changed_fence(args, split)
                    negatives(args, root, rom, start)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--binary", type=Path)
    run(parser.parse_args())
