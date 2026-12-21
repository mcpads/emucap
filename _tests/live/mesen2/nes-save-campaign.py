"""Compare restored RP2A03 recording windows and check the first opcode's bus phase."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import struct
import tempfile

from saved_recording_checks import (
    reject_changed_native_count,
    reject_changed_plan,
    sha,
    stage_save,
)
from support import ROOT, default_binary
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port

raw = importlib.import_module("nes-save-first-fetch")
FENCE = "nes_save_instruction_fence"
PAD_FORMAT = "nes_port0_poll_replay_v1"
PAD_CLASS = "nes_controller_latch_with_cpu"
PAD_WORDS = (0x81, 0x42, 0x24, 0x18)


def verify_pad(cli, ref, req, words, expected_tick):
    bundle = Path(ref["bundle_path"])
    receipt = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-controller-polls",
                bundle,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ]
        )
    )
    assert receipt["polls"] == receipt["replayed"] == len(words), receipt
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    member = next(m for m in manifest["members"] if m["role"] == "events")
    with (bundle / member["path"]).open() as stream:
        samples = [
            r for line in stream if (r := json.loads(line))["class"] == PAD_CLASS
        ]
    latch_ticks = [r["clock"]["tick"] for r in samples]
    samples = [r["payload"] for r in samples]
    assert [p["applied_word"] for p in samples] == list(words), samples
    assert all(
        p["selector"] == 0x4016
        and p["replay_mask"] == 255
        and p["next_cpu_ordinal"] == p["main_cpu_boundary_count"]
        for p in samples
    )
    if expected_tick is not None:
        assert latch_ticks[0] == expected_tick, latch_ticks
        encoded = json.dumps(req["poll_replay"], separators=(",", ":")).encode()
        assert (
            receipt["declared_poll_replay_sha256"]
            == hashlib.sha256(encoded).hexdigest()
        )
        assert (
            samples[0]["next_cpu_ordinal"] == receipt["first_cpu_ordinal"] + 1
        ), samples[0]
        reject_changed_plan(cli, bundle)


def campaign(args, work, rom, save, coordinates, parts):
    work.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(work / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(work, env, args.bin / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        handle = w.launch_frozen("nes", rom)
        st = w.call("status")
        cap = st["recording_capability"]
        assert {
            "next_frame_boundary",
            "reset_release",
            "launch_first_instruction",
        }.issubset(cap["origins"])
        if args.case == "cnrom":
            assert "external_save_alignment" not in cap["origins"] and FENCE not in {
                c["id"] for c in cap["event_classes"]
            }
            print(
                "CNROM retains reset and launch origins; external save is unadvertised"
            )
            return
        assert "external_save_alignment" in cap["origins"]
        save_start = dict(
            path=stage_save(work, save),
            bytes=save.stat().st_size,
            sha256=sha(save),
            alignment_frames=0,
            alignment=dict(
                coordinates,
                runtime_components_sha256=handle["host_build"][
                    "runtime_components_sha256"
                ],
            ),
        )

        def debug(operation, req, error=False):
            return w.call(
                "debug",
                dict(
                    operation=operation,
                    known_capability_revision=st["capability_revision"],
                    arguments=req,
                ),
                error=error,
            )

        def record(req, error=False):
            return debug("record_window", req, error)

        pad = args.case in ("pad", "uxrom-pad")
        if pad:
            assert cap["poll_replay"] == PAD_FORMAT and cap["poll_replay_origins"] == [
                "external_save_alignment"
            ]
        refs = []
        offset = 0
        for i, frames in enumerate(parts):
            req = dict(
                origin="next_frame_boundary" if i else "external_save_alignment",
                frames=frames,
                event_classes=[
                    "frame_boundary",
                    "nes_rp2a03_dispatch",
                    "mesen_instruction_counter_fence" if i else FENCE,
                    "frame_completed",
                ],
                output_root=str(work),
            )
            if i == 0:
                req["save_start"] = save_start
            if pad:
                req["event_classes"] += [PAD_CLASS, "nes_controller_latch_fence"]
                words = PAD_WORDS[offset : offset + 2 * frames]
                entries = [
                    dict(selector=0x4016, controller_word=word) for word in words
                ]
                if i:
                    cursor = debug("read_input_polls", {})
                    replay = importlib.import_module("controller-polls").replay_request(
                        "nes", cursor, entries
                    )
                    debug("queue_input_poll_replay", replay)
                else:
                    req["poll_replay"] = dict(format=PAD_FORMAT, entries=entries)
                    for bad in (
                        dict(selector=0x4017, controller_word=1),
                        dict(selector=0x4016, controller_word=256),
                    ):
                        invalid = dict(
                            req, poll_replay=dict(format=PAD_FORMAT, entries=[bad])
                        )
                        assert "poll_replay" in str(record(invalid, error=True))
            else:
                movie = work / f"{i}.movie"
                movie.write_text("".join(f"{f}:\n" for f in range(frames)))
                req["input_path"] = str(movie)
            ref = record(req)
            if ref["integrity"] != "complete" or ref["dropped"] != 0:
                terminal = json.loads(
                    (Path(ref["bundle_path"]) / "manifest.json").read_bytes()
                )["terminal"]
                raise AssertionError((ref, terminal))
            if pad:
                expected_tick = None
                if not i:
                    tick, owner = map(
                        int, (save.parent / "latch.tsv").read_text().split()
                    )
                    saved = raw.read_rows(save.parent / "capture.tsv")["saved"]
                    assert owner == saved["boundaries"]
                    expected_tick = tick
                verify_pad(args.bin / "emucap", ref, req, words, expected_tick)
                ram = w.call(
                    "read_memory", dict(memory_type="nesMemory", address=0x10, length=2)
                )
                assert ram["hex"] == bytes(words[-2:]).hex(), (words, ram)
                offset += len(words)
            if i == 0:
                bundle = Path(ref["bundle_path"])
                manifest = json.loads((bundle / "manifest.json").read_bytes())
                events = next(m for m in manifest["members"] if m["role"] == "events")
                with (bundle / events["path"]).open() as stream:
                    fences = [
                        row["payload"]
                        for line in stream
                        if (row := json.loads(line))["class"] == FENCE
                    ]
                opening, closing = fences
                phase = closing["pending_fetch_phase"]
                print(
                    f"{args.case} first window {frames} frames ends in fetch phase {phase}",
                    flush=True,
                )
                if frames == 1 and args.case in ("plain", "bus-return"):
                    assert phase == (1 if args.case == "plain" else 2), closing
                    assert closing["pending_pc"] == 0xC015
                    assert (
                        closing["native_fetch_count"]
                        - opening["native_fetch_count"]
                        + 1
                        == closing["ordinal"]
                    )
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
        if not pad:
            ram = w.call(
                "read_memory", dict(memory_type="nesMemory", address=0, length=2)
            )
            assert ram["hex"] == "5aa5", ram
        if len(parts) == 1:
            reject_changed_native_count(
                args.bin / "emucap",
                refs[0],
                FENCE,
                "native_fetch_count",
            )
            reject_changed_native_count(
                args.bin / "emucap", refs[0], FENCE, "observed_reads"
            )
            # Keep both hashes and the dispatch coordinate intact. Change only the DMA-sensitive bus clock.
            w.call("stop", dict(launch_id=handle["launch_id"]))
            handle = None
            handle = w.launch_frozen("nes", rom)
            st = w.call("status")
            if args.case in ("plain", "trainer-dma"):
                declared = save_start["alignment"]
                shifted = dict(
                    declared,
                    prg_offset=declared["prg_offset"] - 0x8000,
                    content_offset=declared["content_offset"] - 0x8000,
                )
                assert rom.read_bytes()[shifted["content_offset"]] == declared["opcode"]
                invalid = dict(req, save_start=dict(save_start, alignment=shifted))
                error = record(invalid, error=True)
                assert "restored NES PRG image offset or opcode differs" in str(
                    error
                ), error
                w.call("stop", dict(launch_id=handle["launch_id"]))
                handle = None
                handle = w.launch_frozen("nes", rom)
                st = w.call("status")
            if pad:
                short = dict(
                    req, poll_replay=dict(format=PAD_FORMAT, entries=entries[:-1])
                )
                lost = record(short)
                assert lost["integrity"] != "complete", lost
                assert debug("read_input_polls", {})["replay_remaining"] == 0
                w.call("stop", dict(launch_id=handle["launch_id"]))
                handle = w.launch_frozen("nes", rom)
                st = w.call("status")
            save_start["alignment"]["fetch_master_tick"] += 1
            failed = record(req)
            assert failed["integrity"] == "unverifiable", failed
        index = work / "campaign.jsonl"
        first = coordinates["native_frame"]
        index.write_text(
            "".join(
                json.dumps(row) + "\n"
                for row in [
                    dict(
                        origin="external_save_alignment",
                        f_start=first,
                        f_end=first + sum(parts),
                    ),
                    *refs,
                ]
            )
        )
        return index
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--binary", type=Path)
    parser.add_argument(
        "--case",
        choices=[
            "plain",
            "trainer-dma",
            "nrom-128",
            "nrom-256",
            "bus-return",
            "cnrom",
            "pad",
            "uxrom-pad",
        ],
        required=True,
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-nes-campaign-") as scratch:
        work = Path(scratch)
        native = (args.binary or default_binary()).resolve()
        app = work / "portable"
        shutil.copytree(native.parent, app, symlinks=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json", app / "settings.json"
        )
        trainer = dma = args.case == "trainer-dma"
        fixture = work / "fixture"
        rom, save = fixture / "banks.nes", fixture / "entry.mss"
        if args.case == "cnrom":
            fixture.mkdir()
            importlib.import_module("nes-irq").cartridge(rom)
            image = bytearray(rom.read_bytes())
            image[6] = 0x30
            rom.write_bytes(image)
            campaign(args, work / "cnrom", rom, None, None, ())
            return
        if args.case.startswith("nrom"):
            fixture.mkdir()
            banks = 1 if args.case == "nrom-128" else 2
            image = bytearray([0xEA]) * (banks * 16384)
            base = len(image) - 16384
            code = bytes.fromhex("a9 5a 85 00 a2 a5 86 01 4c 08 c0")
            image[base : base + len(code)] = code
            image[-6:] = struct.pack("<HHH", 0xC000, 0xC000, 0xC000)
            rom.write_bytes(
                b"NES\x1a" + bytes([banks, 1]) + bytes(10) + image + bytes(8192)
            )
            raw.run_native(app / native.name, rom, "capture", 0xC000)
        elif args.case in ("pad", "uxrom-pad"):
            fixture.mkdir()
            importlib.import_module("portable-input-guests").fixture("nes", rom, None)
            if args.case == "uxrom-pad":
                raw_rom = rom.read_bytes()
                image = bytearray([0xFF]) * 65536
                image[0x8000:0xC000] = raw_rom[16 : 16 + 16384]
                # The fixed reset stub selects bank 2 before entering the guest program.
                image[0xC000:0xC008] = bytes.fromhex("a9 02 8d 00 ff 4c 00 80")
                image[-6:] = struct.pack("<HHH", 0x8100, 0xC000, 0x8000)
                rom.write_bytes(
                    b"NES\x1a" + bytes([4, 1, 0x20]) + bytes(9) + image + bytes(8192)
                )
            # STA $4016 left a pin update pending. The controller latches during LDX.
            raw.run_native(app / native.name, rom, "capture", 0x810A, direct_pad=True)
        elif args.case == "bus-return":
            fixture.mkdir()
            raw.cartridge(rom, False, False)
            raw.run_native(app / native.name, rom, "capture", 0xC015, frame=9)
        else:
            raw.check(app / native.name, fixture, trainer, dma)
        saved, fetched = (
            raw.read_rows(fixture / "capture.tsv")[k] for k in ("saved", "fetch")
        )
        expected_offset = saved["pc"]
        if args.case.startswith("nrom"):
            expected_offset = (banks - 1) * 16384
        elif args.case in ("pad", "uxrom-pad"):
            expected_offset = 0x810A if args.case == "uxrom-pad" else 0x10A
        assert fetched["offset"] == expected_offset, fetched
        coords = dict(
            cpu="rp2a03",
            pc=saved["pc"],
            opcode=fetched["value"],
            native_frame=saved["frame"],
            clock_tick=saved["tick"],
            master_tick=saved["master"],
            fetch_tick=fetched["tick"],
            fetch_master_tick=fetched["master"],
            prg_offset=fetched["offset"],
            content_offset=16 + 512 * trainer + fetched["offset"],
            content_sha256=sha(rom),
            save_sha256=sha(save),
            registers={k: saved[k] for k in ("a", "x", "y", "ps", "sp")},
        )
        indices = [
            campaign(args, work / name, rom, save, coords, parts)
            for name, parts in (("split", (1, 1)), ("whole", (2,)))
        ]
        result = json.loads(
            subprocess.check_output(
                [args.bin / "emucap", "compare-instruction-campaigns", *indices]
            )
        )
        if args.case in ("pad", "uxrom-pad"):
            for side in ("first", "second"):
                polls = result[side]["controller_polls"]
                assert polls["polls"] == polls["replayed"] == len(PAD_WORDS)
        print(
            args.case, result["first"]["instruction_records"], result["dispatch_sha256"]
        )


if __name__ == "__main__":
    main()
