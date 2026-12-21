"""Verify the first restored Allegrex dispatch, two independent launches and a VBlank seam."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from controller_samples import ROOT, launch, step, state, debug, stage_declaration
from dispatch_recording import OP, FENCE, receipt


def record(w, folder, frames, declaration=None, error=False):
    args = dict(
        frames=frames,
        origin="next_frame_boundary",
        require_repeatable=True,
        limits=dict(max_host_ms=120000),
        output_root=str(folder),
        event_classes=["frame_boundary", OP, FENCE, "frame_completed"],
    )
    if declaration is not None:
        args.update(save_start=declaration, origin="external_save_alignment")
        args["event_classes"][2] = "psp_allegrex_save_fence"
    return debug(w, "record_window", args, error)


def check_marked_restore(w, bins, folder, save, decl, regs):
    # Mutate only the serialized witness. The PPST CPU section still restores the original GPRs.
    from struct import pack_into, unpack_from

    raw = save.read_bytes()
    header = bytearray(raw[:176])
    encoded = raw[176:]
    try:
        from compression import zstd
    except ImportError:
        zstd = None
    if unpack_from("<I", header, 4)[0] == 2:
        encoded = (
            zstd.decompress(encoded)
            if zstd
            else subprocess.check_output(["zstd", "-dc"], input=encoded)
        )
    body = bytearray(encoded)
    # Section header followed by disc ID, disc version and boot type.
    rtc = 20 + 16 + 8 + 1
    row = rtc + 1 + 64 + 4
    assert body[:9] == b"SaveStart" and unpack_from("<I", body, 16)[0] == 8 and body[rtc] == 1
    # The generated dispatch guest has never opened either utility dialog.
    # PPST stores a 16-byte section name, its version, then a guest pointer.
    for section in (b"PSPPlaceholderDi", b"PSPHtmlViewerDia"):
        assert body.count(section) == 1, section
        version, address = unpack_from("<II", body, body.index(section) + 16)
        assert version == 1 and address == 0, (section, version, address)

    def write_ppst(path, payload):
        packed = (
            zstd.compress(payload)
            if zstd
            else subprocess.check_output(
                ["zstd", "-cq", f"--stream-size={len(payload)}"], input=payload
            )
        )
        pack_into("<III", header, 4, 2, len(packed), len(payload))
        path.write_bytes(header + packed)

    bad = folder / "mismatched.ppst"
    body[row + 56 + 4] ^= 1  # Witness register r1.
    write_ppst(bad, body)
    altered = json.loads(
        subprocess.check_output([bins / "emucap", "inspect-psp-save", bad])
    )
    assert (
        altered["alignment"]["allegrex_registers_sha256"]
        != decl["alignment"]["allegrex_registers_sha256"]
    )
    error = w.call(
        "load_state", dict(path=str(bad), expected_sha256=altered["sha256"]), error=True
    )
    assert "untouched marked Allegrex" in json.dumps(error), error
    error = record(w, folder, 1, altered, error=True)
    assert "untouched marked Allegrex" in json.dumps(error), error

    # Unmarked software saves retain the RTC and boot records.
    legacy = folder / "legacy.ppst"
    body[16] = 7
    del body[rtc + 1 : row + 888]
    write_ppst(legacy, body)
    old = hashlib.sha256(legacy.read_bytes()).hexdigest()
    w.call("load_state", dict(path=str(legacy), expected_sha256=old), error=True)
    w.call("load_state", dict(path=str(legacy)))
    assert w.call("get_state")["state"] == regs


def run(bins, folder, rom, game):
    folder.mkdir()
    save = folder / "source/park.ppst"
    with launch(folder / "source", rom, bins) as w:
        entry = state(w)[0]["cpu.pc"]
        step(w, 11 if game else 3)
        if game:
            # Leave the generated kernel stub and stop in the game's user address space.
            for _ in range(64):
                w.call("step", dict(unit="instructions", count=1))
                if 0x08800000 <= state(w)[0]["cpu.pc"] < 0x0A000000:
                    break
            else:
                raise AssertionError("no user instruction stop after the retail VBlank")
        else:
            pc = entry + 2 * 4  # MFV, after MTV populated a VFPU register.
            stop = w.call(
                "set_breakpoint",
                dict(
                    kind="exec", memory_type="main", start=pc, end=pc, pause_on_hit=True
                ),
            )
            step(w, 3)
            assert state(w)[0]["cpu.pc"] == pc
            w.call("clear_breakpoint", dict(id=stop["id"]))
        before = w.call("get_state")
        frame = w.call("status")["frame"]
        w.call("save_state", dict(path=str(save)))
        after = w.call("get_state")
        for key in ("processor_observation", "state", "psp_controller"):
            assert before[key] == after[key]
    original = json.loads(
        subprocess.check_output([bins / "emucap", "inspect-psp-save", save])
    )
    marker = original["alignment"]
    assert (
        original["alignment_frames"] == 0
        and original["sha256"] == hashlib.sha256(save.read_bytes()).hexdigest()
    )
    assert marker["saved_vblank"] == frame and marker["pc"] == before["state"]["cpu.pc"]
    assert marker["tick"] == before["processor_observation"]["clock"]["value"]
    if not game:
        assert marker["opcode"] == 0x48690015
    runs = []
    for i, parts in enumerate(([1, 1], [2])):
        directory = folder / f"run-{i}"
        with launch(directory, rom, bins) as w:
            decl = stage_declaration(directory, original)
            staged = Path(decl["path"])
            step(w, i + 1)
            if i == 0:
                old = state(w)
                bad_hash = w.call(
                    "load_state",
                    dict(path=str(staged), expected_sha256="0" * 64),
                    error=True,
                )
                assert "PPST SHA-256 mismatch" in json.dumps(bad_hash), bad_hash
                assert state(w) == old
                for key, value in [
                    ("saved_vblank", frame + 1),
                    ("opcode", marker["opcode"] ^ 1),
                    ("allegrex_registers_sha256", "0" * 64),
                    ("content_sha256", "1" * 64),
                ]:
                    rejected = record(
                        w,
                        directory,
                        1,
                        {**decl, "alignment": {**marker, key: value}},
                        error=True,
                    )
                    assert rejected["error"]["code"] == "recording_failed", rejected
                    assert state(w) == old
                if not game:
                    check_marked_restore(
                        w, bins, directory, staged, decl, before["state"]
                    )
                loaded = w.call(
                    "load_state", dict(path=str(staged), expected_sha256=decl["sha256"])
                )
                assert (
                    loaded["bytes"] == decl["bytes"]
                    and loaded["sha256"] == decl["sha256"]
                )
                assert w.call("get_state")["state"] == before["state"]
                step(w, 1)
            windows = [
                record(w, directory, n, decl if j == 0 else None)
                for j, n in enumerate(parts)
            ]
            runs.append(
                receipt(bins / "emucap", directory, "campaign", windows, not game)
            )
            assert runs[-1]["first"] == dict(
                pc=marker["pc"],
                opcode=marker["opcode"],
                tick=marker["tick"],
                ordinal=0,
                frame=frame,
            )
    assert (
        runs[0]["count"] == runs[1]["count"] and runs[0]["digest"] == runs[1]["digest"]
    )
    subprocess.run(
        [
            bins / "emucap",
            "compare-instruction-campaigns",
            folder / "run-0/campaign.jsonl",
            folder / "run-1/campaign.jsonl",
        ],
        stdout=subprocess.DEVNULL,
        check=True,
    )
    print(
        rom.name,
        "saved frame",
        frame,
        "PC",
        hex(marker["pc"]),
        "tick",
        marker["tick"],
        "matched",
        runs[0]["count"],
        "instructions including",
        runs[0]["delay_slots"],
        "delay slots",
        flush=True,
    )
    return original


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--game", type=Path)
    parser.add_argument("--source", type=Path, default=ROOT / "adapters/ppsspp/work/ppsspp",
                        help="PPSSPP fixture source for an installed build")
    args = parser.parse_args()
    bins = args.bin.resolve()
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        rom = base / "dispatch.prx"
        fixture = [
            sys.executable,
            ROOT / "_tests/native/psp-dispatch-fixture.py",
            "--source",
            args.source.resolve(),
        ]
        subprocess.run([*fixture, "--output", rom], check=True)
        original = run(bins, base / "fixture", rom, False)
        other = base / "other.prx"
        subprocess.run([*fixture, "--output", other, "--rtc"], check=True)
        directory = base / "wrong-media"
        with launch(directory, other, bins) as w:
            decl = stage_declaration(directory, original)
            staged = Path(decl["path"])
            before = state(w)
            load_error = w.call(
                "load_state",
                dict(path=str(staged), expected_sha256=decl["sha256"]),
                error=True,
            )
            record_error = record(w, directory, 1, decl, error=True)
            assert "PPST content SHA-256 mismatch" in json.dumps(load_error), load_error
            assert "external save declaration differs" in json.dumps(record_error), record_error
            assert state(w) == before
        if args.game:
            run(bins, base / "retail", args.game.resolve(), True)
