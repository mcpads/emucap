"""Record ARM and Thumb dispatches from external GBA saves on a portable macOS Mesen host."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import sys
from saved_recording_checks import (
    reject_changed_native_count,
    reject_changed_plan,
    sha,
    stage_save,
)
from support import ROOT, default_binary

sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

guest = importlib.import_module("gba-irq-boundaries")
CPU = "gba_arm7tdmi_dispatch"
FENCE = "gba_save_instruction_fence"


def anchor(folder, native, thumb, keyinput=False):
    bios, rom, _ = guest.firmware_and_rom(
        folder, True, exception_controls=True, thumb=thumb
    )
    pc = guest.BASE + (guest.THUMB_ENTRY if thumb else 0x1B4)
    if keyinput:
        # First restored instruction reads both KEYINPUT bytes. Preserve each IRQ's
        # result in EWRAM at 0x02000020 + 4 * guest acceptance count.
        image = bytearray(rom.read_bytes())
        struct.pack_into(
            "<5I",
            image,
            0x1B4,
            0xE280AC01,  # ADD r10,r0,#0x100
            0xE1DAB3B0,  # LDRH r11,[r10,#0x30]
            0xE081C108,  # ADD r12,r1,r8,LSL #2
            0xE58CB020,  # STR r11,[r12,#0x20]
            0xE25EF004,  # SUBS pc,lr,#4
        )
        rom.write_bytes(image)
        pc = guest.BASE + 0x1B8
    shutil.copyfile(bios, native.parent / "Firmware/gba_bios.bin")
    subprocess.run(
        [
            native,
            "--testRunner",
            "--timeout=30",
            "--donotSaveSettings",
            "--debug.scriptWindow.allowIoOsAccess=true",
            Path(__file__).with_suffix(".lua"),
            rom,
        ],
        env=dict(
            os.environ, EMUCAP_GBA_ANCHOR_DIR=str(folder), EMUCAP_GBA_ANCHOR_PC=str(pc)
        ),
        timeout=55,
        check=True,
    )
    rows = {}
    for line in (folder / "anchor.tsv").read_text().splitlines():
        key, value = line.split("\t")
        rows[key] = json.loads(value)
    coords = {
        key: rows.pop(key)
        for key in ("pc", "opcode", "width", "native_frame", "clock_tick")
    }
    assert coords["pc"] == pc and coords["width"] == (2 if thumb else 4)
    assert rows.pop("source_count") > 0
    rows.pop("callback_byte")
    save = folder / "initial.mss"
    return (
        bios,
        rom,
        save,
        dict(
            **coords,
            cpu="arm7tdmi",
            registers=rows,
            bios_sha256=sha(bios),
            content_sha256=sha(rom),
            save_sha256=sha(save),
        ),
    )


def check_keyinput(cli, ref, entries, expected_polls, restored):
    bundle = Path(ref["bundle_path"])
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    command = [
        cli,
        "verify-controller-polls",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    receipt = json.loads(subprocess.check_output(command))
    assert receipt["polls"] == receipt["replayed"] == expected_polls
    if not restored:
        return
    plan = manifest["request"]["poll_replay"]
    assert plan["entries"] == entries
    assert (
        receipt["declared_poll_replay_sha256"]
        == hashlib.sha256(json.dumps(plan, separators=(",", ":")).encode()).hexdigest()
    )
    member = next(m for m in manifest["members"] if m["role"] == "events")
    with (bundle / member["path"]).open() as f:
        rows = [json.loads(line) for line in f]
    cpu = [r for r in rows if r["class"] == CPU]
    polls = [r for r in rows if r["class"] == "gba_keyinput_read_with_cpu"]
    opening = next(r for r in rows if r["class"] == FENCE)
    assert cpu[0]["payload"]["pc"] == 0x080001B8
    assert all(
        r["payload"]["next_cpu_ordinal"] == opening["payload"]["native_count"] + 1
        for r in polls[:2]
    )
    assert [r["payload"]["selector"] for r in polls[:2]] == [0x130, 0x131]
    reject_changed_plan(cli, bundle)


def launch(folder, inputs, args, parts, keyinput=False):
    folder.mkdir()
    bios, rom, save, coords = inputs
    env = dict(
        os.environ,
        EMUCAP_GBA_BIOS=str(bios),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
    )
    if args.native:
        env["MESEN_BIN"] = str(args.native)
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(folder, env, args.bin / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        handle = w.launch_frozen("gba", rom)
        st = w.call("status")
        component = handle["host_build"]["runtime_components_sha256"]
        assert st["host_build"]["firmware_manifest_sha256"] == sha(bios)
        declared = dict(
            path=stage_save(folder, save),
            bytes=save.stat().st_size,
            sha256=sha(save),
            alignment_frames=0,
            alignment=dict(**coords, runtime_components_sha256=component),
        )

        def debug(operation, arguments):
            return w.call(
                "debug",
                dict(
                    operation=operation,
                    known_capability_revision=st["capability_revision"],
                    arguments=arguments,
                ),
            )

        refs = []
        consumed_frames = 0
        for i, frames in enumerate(parts):
            origin = "next_frame_boundary" if i else "external_save_alignment"
            classes = [
                "frame_boundary",
                CPU,
                "mesen_instruction_counter_fence" if i else FENCE,
                "frame_completed",
            ]
            req = dict(
                origin=origin,
                frames=frames,
                output_root=str(folder),
                event_classes=classes,
            )
            if not i:
                req["save_start"] = declared
            if keyinput:
                classes.extend(
                    [
                        "gba_keyinput_read_with_cpu",
                        "gba_keyinput_read_fence",
                        "mesen_controller_poll_context",
                    ]
                )
                words = [(0x5A, 1), (0xA5, 2)][
                    consumed_frames : consumed_frames + frames
                ]
                entries = [
                    dict(selector=selector, controller_word=value)
                    for word in words
                    for selector, value in zip((0x130, 0x131), word, strict=True)
                ]
                if i == 0:
                    req["poll_replay"] = dict(
                        format="gba_keyinput_poll_replay_v1", entries=entries
                    )
                else:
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
                consumed_frames += frames
            else:
                movie = folder / f"input-{i}.movie"
                movie.write_text("".join(f"{frame}:\n" for frame in range(frames)))
                req["input_path"] = str(movie)
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=req,
                ),
            )
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            if keyinput:
                check_keyinput(
                    args.bin / "emucap", refs[-1], entries, len(entries), i == 0
                )
        if keyinput:
            ram = w.call(
                "read_memory",
                dict(memory_type="gbaMemory", address=0x02000024, length=8),
            )["hex"]
            assert ram == "5a010000a5020000", ram
        if len(parts) == 1:
            reject_changed_native_count(
                args.bin / "emucap", refs[0], FENCE, "restored_dispatch_count"
            )
            bad_regs = dict(coords["registers"])
            bad_regs["r14_irq"] ^= 4
            wrong = dict(
                declared, alignment=dict(declared["alignment"], registers=bad_regs)
            )
            w.call("stop", dict(launch_id=handle["launch_id"]))
            handle = None
            handle = w.launch_frozen("gba", rom)
            st = w.call("status")
            before = set(folder.glob("capture-*"))
            bad_req = dict(req, save_start=wrong)
            failure = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=bad_req,
                ),
                error=True,
            )
            assert "restored register differs: r14_irq" in str(failure), failure
            assert set(folder.glob("capture-*")) == before
            if keyinput:
                w.call("stop", dict(launch_id=handle["launch_id"]))
                handle = None
                handle = w.launch_frozen("gba", rom)
                st = w.call("status")
                # A high KEYINPUT byte has only two editable bits. Fail on the
                # second read after a successfully consumed low byte.
                entries = [dict(e) for e in req["poll_replay"]["entries"]]
                entries[1]["controller_word"] ^= 0x80
                bad = debug(
                    "record_window",
                    dict(req, poll_replay=dict(req["poll_replay"], entries=entries)),
                )
                assert bad["integrity"] == "unverifiable", bad
                assert debug("read_input_polls", {})["replay_remaining"] == 0
                failed = subprocess.run(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        bad["bundle_path"],
                        "--manifest-sha256",
                        bad["manifest_sha256"],
                    ],
                    capture_output=True,
                )
                assert failed.returncode, failed.stdout
        index = folder / "campaign.ndjson"
        start = coords["native_frame"]
        index.write_text(
            "".join(
                json.dumps(x) + "\n"
                for x in [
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--native", type=Path)
    parser.add_argument("--case", choices=("arm", "thumb", "keyinput"))
    args = parser.parse_args()
    native = (args.native or default_binary()).resolve()
    with tempfile.TemporaryDirectory(prefix="emucap-gba-save-") as tmp:
        work = Path(tmp)
        # The release package ships runtime/Mesen and a sibling lib directory.
        # Write the fixture BIOS and settings only into a private copy.
        package = native.parent.parent
        if native.name == "Mesen.exe" and (native.parent / "NATIVE-PACKAGE.json").is_file():
            source, copy = native.parent, work / "package"
        elif native.parent.name == "runtime" and (package / "NATIVE-PACKAGE.json").is_file():
            source, copy = package, work / "package"
        else:
            source = next((p for p in native.parents if p.suffix == ".app"), None)
            if source is None:
                parser.error("--native must point to Mesen in a release package or macOS app")
            copy = work / "Mesen.app"
        shutil.copytree(source, copy, symlinks=True)
        raw = copy / native.relative_to(source)
        (raw.parent / "Firmware").mkdir(exist_ok=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json",
            raw.parent / "settings.json",
        )
        for thumb, keyinput in ((False, False), (True, False), (False, True)):
            mode = "keyinput" if keyinput else "thumb" if thumb else "arm"
            if args.case and args.case != mode:
                continue
            folder = work / mode
            folder.mkdir()
            inputs = anchor(folder, raw, thumb, keyinput)
            split = launch(folder / "split", inputs, args, [1, 1], keyinput)
            whole = launch(folder / "whole", inputs, args, [2], keyinput)
            proof = json.loads(
                subprocess.check_output(
                    [args.bin / "emucap", "compare-instruction-campaigns", split, whole]
                )
            )
            if keyinput:
                for side in ("first", "second"):
                    polls = proof[side]["controller_polls"]
                    assert polls["polls"] == polls["replayed"] == 4, polls
            print(
                mode,
                hex(inputs[3]["pc"]),
                proof["first"]["instruction_records"],
                proof["dispatch_sha256"],
                flush=True,
            )
