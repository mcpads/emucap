"""Read a managed frozen save, restore in another bank, then replay the first Z80 input."""

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from support import ROOT

native = importlib.import_module("sms-save-first-fetch")
fixture = importlib.import_module("gb-p1-recording")


@contextmanager
def session(args, folder, rom):
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(fixture.free_port()),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    w = fixture.Witness(folder, env, args.bin / "emucap-mcp")
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("gamegear", rom, execution_profile="repeatable")
        try:
            yield w
        finally:
            w.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        w.process.close()


def first_read(w, word=None):
    def debug(op, args):
        return w.call(
            "debug",
            dict(
                operation=op,
                arguments=args,
                known_capability_revision=w.call("status")["capability_revision"],
            ),
        )

    cursor = debug("read_input_polls", {})
    if word is not None:
        debug(
            "queue_input_poll_replay", fixture.polls.replay_request("", cursor, [word])
        )
    w.call(
        "set_breakpoint",
        dict(
            kind="opcode_fetch",
            memory_type="smsMemory",
            start=0x8000,
            end=0x8000,
            pause_on_hit=False,
        ),
    )
    w.call("step", dict(unit="instructions", count=2))
    page = debug("read_input_polls", dict(after_sequence=cursor["last_sequence"]))
    assert (
        page["last_sequence"] == cursor["last_sequence"] + 1
        and not page["dropped_before_cursor"]
    )
    (row,) = page["entries"]
    hits = [
        e for e in w.call("poll_events")["events"] if e.get("kind") == "opcode_fetch"
    ]
    (hit,) = hits
    assert (
        hit["fetch"]["value"] == 0xDB and hit["fetch"]["mapping"]["offset"] == 0xC000
    ), hit
    assert (
        w.call("read_memory", dict(memory_type="smsMemory", address=0xC010, length=1))[
            "hex"
        ].lower()
        == f"{row['controller_word']:02x}"
    )
    return hit, row


def check(args, folder, mode):
    folder.mkdir()
    port = 0 if mode == "gg" else 0xDE
    rom = folder / f"guest.{mode}"
    native.cartridge(rom, mode == "sms", port)
    save = folder / "boundary.mss"

    def state(w):
        return w.call("get_state")["processor_observation"]

    with session(args, folder / "source", rom) as w:
        w.call("step", dict(unit="instructions", count=9))
        before = state(w)
        assert before["pc"] == 0x8000, before
        w.call("save_state", dict(path=str(save)))
        assert state(w) == before
        info = json.loads(
            subprocess.check_output(
                [args.bin / "emucap", "inspect-sms-save", save, "--rom", rom]
            )
        )
        assert info["repeatable_start"] and info["model"] == mode
        assert info["save_sha256"] == hashlib.sha256(save.read_bytes()).hexdigest()
        assert (
            info["clock_tick"] == before["clock"]["value"]
            and info["pc"] == before["pc"]
        )
        original, first = first_read(w)
    with session(args, folder / "replay", rom) as w:
        w.call("step", dict(unit="instructions", count=15))
        parked = state(w)
        assert (
            parked["pc"] == before["pc"]
            and w.call(
                "read_memory", dict(memory_type="smsMemory", address=0x8000, length=1)
            )["hex"].lower()
            == "af"
        )
        w.call("load_state", dict(path=str(save)))
        loaded = state(w)
        assert (
            loaded["clock_epoch"] != parked["clock_epoch"]
            and loaded["clock"]["value"] == info["clock_tick"]
        )
        word = first["controller_word"] ^ first["replay_mask"]
        observed, applied = first_read(w, dict(selector=port, controller_word=word))
        assert (
            observed["processor_observation"]["clock"]["value"]
            == original["processor_observation"]["clock"]["value"]
            == info["clock_tick"] + 4
        )
        assert (
            first["clock"] == applied["clock"]
            and applied["replayed"]
            and applied["controller_word"] == word
        )
        print(
            mode,
            "managed",
            before["pc"],
            info["clock_tick"],
            applied["clock"],
            hex(word),
            flush=True,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-sms-managed-save-") as d:
        for mode in ("gg", "sms"):
            check(args, Path(d) / mode, mode)
