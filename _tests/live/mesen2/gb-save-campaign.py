"""Compare managed DMG and CGB instruction windows from the first restored cartridge fetch."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from saved_recording_checks import (
    reject_changed_native_count,
    reject_changed_plan,
    sha,
    stage_save,
)
from support import ROOT, default_binary

sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

raw = importlib.import_module("gb-save-first-fetch")
FENCE = "gb_save_instruction_fence"


def map_banks(rom):
    image = bytearray(rom.read_bytes()) + bytearray(0x8000)
    image[0x147:0x149] = bytes([1, 1])  # MBC1, four 16 KiB banks.

    def code(offset, asm):
        data = bytes.fromhex(asm)
        image[offset : offset + len(data)] = data

    code(0x150, "f3 3e02 ea0020 c30040")  # Enter bank 2.
    code(0x8000, "065a 3e01 ea0020")  # LD B,$5a then select bank 1.
    code(0xC000, "065a")  # Same byte and operand in a different bank.
    code(0x4007, "c30040")  # Run the other bank at the same PC.
    code(0x4000, "0ea5 c32040")  # LD C,$a5 then publish B,C.
    code(0x4020, "78 ea20c0 79 ea21c0 af e00f 3e01 eaffff fb 00 76 18fd")
    image[0x14D] = (-sum(image[0x134:0x14D]) - 25) & 255
    image[0x14E:0x150] = bytes(2)
    image[0x14E:0x150] = (sum(image) & 65535).to_bytes(2, "big")
    rom.write_bytes(image)


def p1_program(rom):
    image = bytearray(rom.read_bytes())

    def code(pc, hex_bytes):
        data = bytes.fromhex(hex_bytes)
        image[pc : pc + len(data)] = data

    # Halt between VBlanks. The handler stores every P1 answer consecutively in WRAM.
    code(0x150, "f3 31f0df af e00f 2120c0 3e20 e000 3e01 eaffff fb 00 76 18fd")
    code(0x40, "c38004")
    code(0x480, "f000 22 f000 22 3e10 e000 f000 22 3e20 e000 d9")
    image[0x14E:0x150] = bytes(2)
    image[0x14E:0x150] = (sum(image) & 65535).to_bytes(2, "big")
    rom.write_bytes(image)


P1_INPUT = ((0xE1, 0xE2, 0xD4), (0xE8, 0xE7, 0xDB))
P1_FORMAT = "gb_p1_poll_replay_v1"


def p1_entries(first_frame, frames):
    return [
        dict(selector=0xFF00 | (word & 0x30), controller_word=word)
        for values in P1_INPUT[first_frame : first_frame + frames]
        for word in values
    ]


def anchor(folder, native, rom, double_speed, pc, offset):
    result = folder / "boundary.tsv"
    save = folder / "initial.mss"
    subprocess.run(
        [
            native,
            "--testRunner",
            "--timeout=30",
            "--donotSaveSettings",
            "--debug.scriptWindow.allowIoOsAccess=true",
            Path(raw.__file__).with_suffix(".lua"),
            rom,
        ],
        env=dict(
            os.environ,
            EMUCAP_GB_SAVE_RESULT=str(result),
            EMUCAP_GB_SAVE_MEMBER=str(save),
            EMUCAP_GB_SAVE_PC=str(pc),
        ),
        timeout=50,
        check=True,
    )
    if pc == 0x150:
        raw.check(result, double_speed, rom.suffix == ".gbc")
    row = result.read_text().splitlines()[0].split("\t")
    regs = dict(
        zip(
            "a flags b c d e h l sp halt_counter ime ei_pending halt_bug stopped".split(),
            [json.loads(x) for x in row[10:]],
            strict=True,
        )
    )
    return save, dict(
        cpu="sm83",
        pc=int(row[3]),
        opcode=int(row[2]),
        content_offset=offset,
        native_frame=int(row[8]),
        clock_tick=int(row[4]),
        key1=int(row[9]),
        registers=regs,
        content_sha256=sha(rom),
        bios_sha256=sha(Path(str(save) + ".boot")),
        save_sha256=sha(save),
    )


def launch(folder, args, rom, save, coords, parts):
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        handle = w.launch_frozen(rom.suffix[1:], rom)
        st = w.call("status")
        assert st["host_build"]["firmware_manifest_sha256"] == coords["bios_sha256"]
        save_start = dict(
            path=stage_save(folder, save),
            bytes=save.stat().st_size,
            sha256=sha(save),
            alignment_frames=0,
            alignment=dict(
                coords,
                runtime_components_sha256=handle["host_build"][
                    "runtime_components_sha256"
                ],
            ),
        )
        refs = []
        p1 = coords["pc"] == 0x480
        recorded_frames = 0

        def debug(operation, arguments):
            return w.call(
                "debug",
                dict(
                    operation=operation,
                    known_capability_revision=st["capability_revision"],
                    arguments=arguments,
                ),
            )

        for i, n in enumerate(parts):
            req = dict(
                origin="next_frame_boundary" if i else "external_save_alignment",
                frames=n,
                output_root=str(folder),
                event_classes=[
                    "frame_boundary",
                    "gb_sm83_dispatch",
                    "mesen_instruction_counter_fence" if i else FENCE,
                    "frame_completed",
                ],
            )
            if not i:
                req["save_start"] = save_start
            if p1:
                req["event_classes"].extend(
                    [
                        "gb_p1_read_with_cpu",
                        "gb_p1_read_fence",
                        "mesen_controller_poll_context",
                    ]
                )
                entries = p1_entries(recorded_frames, n)
                if i:
                    cur = debug("read_input_polls", {})
                    debug(
                        "queue_input_poll_replay",
                        dict(
                            generation=cur["generation"],
                            clock_epoch=cur["clock_epoch"],
                            after_sequence=cur["last_sequence"],
                            entries=entries,
                        ),
                    )
                else:
                    req["poll_replay"] = dict(format=P1_FORMAT, entries=entries)
            else:
                movie = folder / f"{i}.movie"
                movie.write_text("".join(f"{f}:\n" for f in range(n)))
                req["input_path"] = str(movie)
            ref = debug("record_window", req)
            recorded_frames += n
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            if p1:
                cmd = [
                    args.bin / "emucap",
                    "verify-controller-polls",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ]
                receipt = json.loads(subprocess.check_output(cmd))
                assert receipt["polls"] == receipt["replayed"] == len(entries)
                if not i:
                    plan = json.dumps(
                        req["poll_replay"], separators=(",", ":")
                    ).encode()
                    assert (
                        receipt["declared_poll_replay_sha256"]
                        == hashlib.sha256(plan).hexdigest()
                    )
                    bundle = Path(ref["bundle_path"])
                    manifest = json.loads((bundle / "manifest.json").read_bytes())
                    reject_changed_plan(args.bin / "emucap", bundle)
                    event_path = next(
                        x["path"] for x in manifest["members"] if x["role"] == "events"
                    )
                    with (bundle / event_path).open() as f:
                        rows = [json.loads(line) for line in f]
                    opening = next(
                        r["payload"]["native_count"]
                        for r in rows
                        if r["class"] == FENCE
                    )
                    first = next(r for r in rows if r["class"] == "gb_p1_read_with_cpu")
                    assert (
                        first["payload"]["next_cpu_ordinal"] == opening + 1
                        and first["payload"]["selector"] == 0xFF20
                    )
        if p1:
            ram = w.call(
                "read_memory",
                dict(memory_type="gameboyMemory", address=0xC020, length=6),
            )
            assert (
                ram["hex"]
                == bytes(word for values in P1_INPUT for word in values).hex()
            ), ram
            if len(parts) == 1:
                w.call("stop", dict(launch_id=handle["launch_id"]))
                handle = None
                handle = w.launch_frozen(rom.suffix[1:], rom)
                st = w.call("status")
                entries = [dict(e) for e in req["poll_replay"]["entries"]]
                entries[1]["controller_word"] ^= 0x40  # P1 bits 7:6 are read-only.
                failed = debug(
                    "record_window",
                    dict(req, poll_replay=dict(format=P1_FORMAT, entries=entries)),
                )
                assert failed["integrity"] == "unverifiable", failed
                assert debug("read_input_polls", {})["replay_remaining"] == 0
                result = subprocess.run(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        failed["bundle_path"],
                        "--manifest-sha256",
                        failed["manifest_sha256"],
                    ],
                    capture_output=True,
                )
                assert result.returncode, result.stdout
        if coords["content_offset"] == 0x8000:
            memory = w.call(
                "read_memory",
                dict(memory_type="gameboyMemory", address=0xC020, length=2),
            )
            assert memory["hex"] == "5aa5", memory
            events = []
            for ref in refs:
                bundle = Path(ref["bundle_path"])
                m = json.loads((bundle / "manifest.json").read_bytes())
                path = next(x["path"] for x in m["members"] if x["role"] == "events")
                with (bundle / path).open() as f:
                    events.extend(
                        r["payload"]["opcode_prefix"]
                        for line in f
                        if (r := json.loads(line))["class"] == "gb_sm83_dispatch"
                        and r["payload"]["pc"] == 0x4000
                    )
            assert events[:2] == [0x06, 0x0E], events
            if len(parts) == 1:
                reject_changed_native_count(
                    args.bin / "emucap", refs[0], FENCE, "native_fetch_count"
                )
                w.call("stop", dict(launch_id=handle["launch_id"]))
                handle = None
                handle = w.launch_frozen(rom.suffix[1:], rom)
                st = w.call("status")
                wrong = dict(
                    save_start,
                    alignment=dict(save_start["alignment"], content_offset=0xC000),
                )
                before = set(folder.glob("capture-*"))
                error = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=st["capability_revision"],
                        arguments=dict(req, save_start=wrong),
                    ),
                    error=True,
                )
                assert "first serviced SM83 opcode or cartridge mapping differs" in str(
                    error
                ), error
                assert set(folder.glob("capture-*")) == before
        index = folder / "campaign.jsonl"
        start = coords["native_frame"]
        index.write_text(
            "".join(
                json.dumps(row) + "\n"
                for row in [
                    dict(
                        origin="external_save_alignment",
                        f_start=start,
                        f_end=start + sum(parts),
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


CASES = (
    "gb",
    "gbc",
    "gbc-double",
    "gb-mbc1",
    "gbc-mbc1",
    "gb-p1",
    "gbc-p1",
    "gbc-double-p1",
)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--header", type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--case", choices=CASES)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-sm83-campaign-") as tmp:
        work = Path(tmp)
        native = (args.binary or default_binary()).resolve()
        app = next((p for p in native.parents if p.suffix == ".app"), None)
        if app:
            copy = work / "Mesen.app"
            shutil.copytree(app, copy, symlinks=True)
            native = copy / native.relative_to(app)
            shutil.copyfile(
                ROOT / "adapters/mesen2/portable-settings.json",
                native.parent / "settings.json",
            )
        for case in CASES:
            if args.case and case != args.case:
                continue
            folder = work / case
            folder.mkdir()
            double = case.startswith("gbc-double")
            rom = folder / ("irq." + case.split("-")[0])
            raw.guest.cartridge(args.header, rom, double_speed=double)
            banked = case.endswith("mbc1")
            if banked:
                map_banks(rom)
            pc, offset = (0x4000, 0x8000) if banked else (0x150, 0x150)
            if case.endswith("-p1"):
                p1_program(rom)
                pc = offset = 0x480
            save, coords = anchor(folder, native, rom, double, pc, offset)
            split = launch(folder / "split", args, rom, save, coords, [1, 1])
            whole = launch(folder / "whole", args, rom, save, coords, [2])
            receipt = json.loads(
                subprocess.check_output(
                    [args.bin / "emucap", "compare-instruction-campaigns", split, whole]
                )
            )
            if case.endswith("-p1"):
                for side in ("first", "second"):
                    polls = receipt[side]["controller_polls"]
                    assert polls["polls"] == polls["replayed"] == 6, polls
            print(
                case,
                receipt["first"]["instruction_records"],
                receipt["dispatch_sha256"],
                flush=True,
            )


if __name__ == "__main__":
    main()
