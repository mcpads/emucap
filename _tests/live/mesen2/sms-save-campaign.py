"""Compare independent split and continuous recordings from the saved first Z80 port read."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

from saved_recording_checks import (
    reject_changed_native_count,
    reject_changed_plan,
    stage_save,
)
from support import ROOT

managed = importlib.import_module("sms-managed-save")
FENCE = "sms_save_instruction_fence"


def guest(rom, mode):
    port = 0 if mode == "gg" else 0xDE
    managed.native.cartridge(rom, mode == "sms", port)
    image = bytearray(rom.read_bytes())
    # Sample a second port once per frame after scanline 100, then wait for wrap.
    loop = bytes.fromhex("db7e fe64 38fa dbdc 3211c0 db7e fe64 30fa c30580")
    image[0xC005 : 0xC005 + len(loop)] = loop
    rom.write_bytes(image)


def record(args, folder, rom, start, parts, plans):
    refs = []
    frame = 0
    mode = rom.suffix[1:]
    with managed.session(args, folder, rom) as w:
        start = dict(start, path=stage_save(folder, start["path"]))
        revision = w.call("status")["capability_revision"]

        def debug(operation, arguments):
            return w.call(
                "debug",
                dict(
                    operation=operation,
                    arguments=arguments,
                    known_capability_revision=revision,
                ),
            )

        for i, length in enumerate(parts):
            joint = f"{mode}_controller_read_with_cpu"
            entries = [
                entry for plan in plans[frame : frame + length] for entry in plan
            ]
            req = dict(
                origin="next_frame_boundary" if i else "external_save_alignment",
                frames=length,
                output_root=str(folder),
                event_classes=[
                    "frame_boundary",
                    "sms_z80_dispatch",
                    "mesen_instruction_counter_fence" if i else FENCE,
                    "frame_completed",
                    joint,
                    f"{mode}_controller_read_fence",
                    "mesen_controller_poll_context",
                ],
            )
            if i:
                cursor = debug("read_input_polls", {})
                debug(
                    "queue_input_poll_replay",
                    managed.fixture.polls.replay_request("", cursor, entries),
                )
            else:
                req.update(
                    save_start=start,
                    poll_replay=dict(
                        format="sms_z80_port_read_replay_v1", entries=entries
                    ),
                )
            ref = debug("record_window", req)
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            receipt = json.loads(
                subprocess.check_output(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ]
                )
            )
            assert receipt["polls"] == receipt["replayed"] == len(entries), receipt
            frame += length
        ram = w.call(
            "read_memory", dict(memory_type="smsMemory", address=0xC010, length=2)
        )
        assert (
            ram["hex"].lower()
            == bytes(
                [plans[0][0]["controller_word"], plans[-1][-1]["controller_word"]]
            ).hex()
        ), ram
    if len(parts) == 1:
        reject_changed_plan(args.bin / "emucap", Path(refs[0]["bundle_path"]))
        reject_changed_native_count(
            args.bin / "emucap", refs[0], FENCE, "primary_reads"
        )
    index = folder / "campaign.jsonl"
    first = start["alignment"]["saved_z80"]["native_frame"]
    header = dict(origin="external_save_alignment", f_start=first, f_end=first + frame)
    index.write_text("".join(json.dumps(row) + "\n" for row in (header, *refs)))
    return index


def check_movie(args, folder, rom, start):
    with managed.session(args, folder, rom) as w:
        start = dict(start, path=stage_save(folder, start["path"]))
        movie = folder / "neutral.movie"
        movie.write_text("0:\n")
        req = dict(
            origin="external_save_alignment",
            frames=1,
            output_root=str(folder),
            input_path=str(movie),
            save_start=start,
            event_classes=[
                "frame_boundary",
                "sms_z80_dispatch",
                FENCE,
                "frame_completed",
            ],
        )
        command = dict(
            operation="record_window",
            known_capability_revision=w.call("status")["capability_revision"],
        )
        saved = start["alignment"]["saved_z80"]
        wrong = dict(
            start,
            alignment=dict(
                saved_z80=dict(
                    saved,
                    registers=dict(saved["registers"], r=saved["registers"]["r"] ^ 1),
                )
            ),
        )
        error = w.call(
            "debug", dict(command, arguments=dict(req, save_start=wrong)), error=True
        )
        assert "differ" in str(error).lower(), error
        ref = w.call("debug", dict(command, arguments=req))
        assert ref["integrity"] == "complete" and not ref["dropped"], ref
        subprocess.run(
            [
                args.bin / "emucap",
                "verify-instruction-trace",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )


def check(args, folder, mode):
    folder.mkdir()
    rom = folder / f"poll.{mode}"
    guest(rom, mode)
    save = folder / "source" / "initial.mss"
    with managed.session(args, folder / "source", rom) as w:
        w.call("step", dict(unit="instructions", count=9))
        w.call("save_state", dict(path=str(save)))
    coord = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "inspect-sms-save", save, "--rom", rom]
        )
    )
    coord.pop("mapper")
    start = dict(
        path=str(save),
        bytes=coord["save_bytes"],
        sha256=coord["save_sha256"],
        alignment_frames=0,
        alignment=dict(saved_z80=coord),
    )
    check_movie(args, folder / "movie", rom, start)
    first = dict(
        selector=0 if mode == "gg" else 0xDE,
        controller_word=0x40 if mode == "gg" else 0xC0,
    )
    plans = [
        [first, dict(selector=0xDC, controller_word=0xF5)],
        [dict(selector=0xDC, controller_word=0xEA)],
    ]
    indices = [
        record(args, folder / name, rom, start, parts, plans)
        for name, parts in (("split", [1, 1]), ("whole", [2]))
    ]
    result = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "compare-instruction-campaigns", *indices]
        )
    )
    for side in ("first", "second"):
        polls = result[side]["controller_polls"]
        assert polls["polls"] == polls["replayed"] == 3, polls
    print(
        mode,
        result["first"]["instruction_records"],
        result["dispatch_sha256"],
        flush=True,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--mode", choices=("gg", "sms"))
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-z80-campaign-") as tmp:
        for mode in (args.mode,) if args.mode else ("gg", "sms"):
            check(args, Path(tmp) / mode, mode)
