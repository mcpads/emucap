"""Check native controller publication and HLE copies against guest RAM and a restored sample ring."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, core_binary, free_port
from saved_recording_checks import sha, stage_save

MAIN = 0x08800000
CROSS_LEFT = 0x4080
CIRCLE = 0x2000


def stage_psp_save(folder, save, expected):
    path = Path(stage_save(folder, save, name="origin.ppst"))
    assert sha(path) == expected
    return path


def stage_declaration(folder, declaration):
    path = stage_psp_save(folder, declaration["path"], declaration["sha256"])
    return dict(declaration, path=str(path))


@contextmanager
def launch(folder, rom, bins):
    if not __debug__:
        raise RuntimeError("run with Python assertions enabled")
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EXPORT_ROOT=str(folder.resolve()),
        EMUCAP_MEMORY_IMPORT_ROOT=str(folder.resolve()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_PSP_BRIDGE_BIN=str(core_binary(bins, "emucap-ppsspp-bridge")),
    )
    w = Witness(folder, env, core_binary(bins, "emucap-mcp"))
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call("launch_plan", dict(system="psp", content_path=str(rom.resolve())))
        assert plan["ready_to_launch"], plan
        session = w.launch_frozen("psp", rom, execution_profile="repeatable")
        try:
            yield w
        finally:
            stopped = w.call("stop", {"launch_id": session["launch_id"]})
            assert stopped["stopped"], stopped
    finally:
        w.process.close()


def buttons(w, *names):
    status = w.call("status")
    w.call(
        "debug",
        dict(
            operation="set_input",
            known_capability_revision=status["capability_revision"],
            arguments=dict(port=0, buttons=list(names)),
        ),
    )


def check_page(w, history, mode):
    status = w.call("status")
    assert status["input_poll_capability"]["domain"] == "psp_controller_sample"
    assert status["capability_notes"]["controller_history"]["capacity"] == 64

    def read(after, limit):
        return w.call(
            "debug",
            dict(
                operation="read_input_polls",
                known_capability_revision=status["capability_revision"],
                arguments=dict(after_sequence=after, limit=limit),
            ),
        )

    expected = [e for e in history["entries"] if e["kind"] == mode + "_sample"]
    p = read(0, 1)
    assert p["last_sequence"] == int(history["samples"]) and p["clock_epoch"] == int(
        history["epoch"]
    )
    assert p["generation"] and p["first_available"] == int(
        expected[0]["sample_sequence"]
    )
    assert p["dropped_before_cursor"] == p["first_available"] - 1
    rest = read(p["next_sequence"], 64)
    assert rest["dropped_before_cursor"] == 0
    entries = p["entries"] + rest["entries"]
    assert len(entries) == len(expected)
    for e, observed in zip(entries, expected):
        assert (
            e["sequence"],
            e["controller_word"],
            e["selector"],
            e["clock"]["value"],
        ) == (
            int(observed["sample_sequence"]),
            observed["buttons"],
            int(mode == "timer"),
            int(observed["service_tick"]),
        )


def step(w, n):
    w.call("step", dict(unit="frames", count=n))


def state(w):
    raw = w.call("get_state")
    h = raw["psp_controller"]
    clock = raw["processor_observation"]
    assert h["version"] == 1 and h["clock_domain"] == clock["clock"]["domain"]
    assert int(h["epoch"]) == clock["clock_epoch"]
    assert (
        len(h["entries"])
        == min(64, int(h["events"]))
        == int(h["events"]) - int(h["first_retained"])
    )
    return raw["state"], h


def check_copies(w, h):
    entries = h["entries"]
    ticks = [int(e["service_tick"]) for e in entries]
    ordinals = [int(e["next_cpu_ordinal"]) for e in entries]
    assert ticks == sorted(ticks) and ordinals == sorted(ordinals)
    samples = {
        e["sample_sequence"]: e for e in entries if e["kind"].endswith("_sample")
    }
    last = {}
    for e in entries:
        if e["kind"] not in ("peek", "read"):
            assert "syscall" not in e
        if "guest_address" not in e:
            continue
        src = samples.get(e["sample_sequence"])
        if src:
            assert (
                src["slot"] == e["slot"] and src["sample_us_low"] == e["sample_us_low"]
            )
            assert src["analog_le"] == e["analog_le"]
            assert e["buttons"] == (
                src["buttons"] ^ (0xFFFFFFFF if e["negative"] else 0)
            )
        last[e["guest_address"]] = e
    for address, e in last.items():
        data = bytes.fromhex(
            w.call(
                "read_memory",
                dict(memory_type="main", address=address - MAIN, length=16),
            )["hex"]
        )
        assert struct.unpack_from("<III", data) == (
            e["sample_us_low"],
            e["buttons"],
            e["analog_le"],
        )
    return entries


def compare_dispatch(w, folder, bins, before, frames=2, fixture=True):
    status = w.call("status")
    record = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=dict(
                frames=frames,
                origin="next_frame_boundary",
                output_root=str(folder),
                limits=dict(max_host_ms=120000),
                require_repeatable=True,
                event_classes=[
                    "frame_boundary",
                    "psp_allegrex_instruction",
                    "psp_allegrex_instruction_fence",
                    "frame_completed",
                ],
            ),
        ),
    )
    path = Path(record["bundle_path"])
    subprocess.run(
        [
            bins / "emucap",
            "verify-instruction-trace",
            path,
            "--manifest-sha256",
            record["manifest_sha256"],
        ],
        stdout=subprocess.DEVNULL,
        check=True,
    )
    _, h = state(w)
    rows = check_copies(w, h) if fixture else h["entries"]
    start = int(before["events"]) - int(h["first_retained"])
    assert start >= 0, "controller history overflowed inside the comparison interval"
    calls = {}
    for e in rows[start:]:
        if e["kind"] in ("peek", "read"):
            calls.setdefault(int(e["next_cpu_ordinal"]) - 1, []).append(e)
        else:
            assert "syscall" not in e
    count = direct = 0
    for member in sorted((path / "events").glob("*.ndjson")):
        with member.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] != "psp_allegrex_instruction":
                    continue
                p = event["payload"]
                count += 1
                for e in calls.pop(p["ordinal"], []):
                    assert p["opcode"] & 0xFC00003F == 0x0C
                    assert e["syscall"] == dict(
                        ordinal=str(p["ordinal"]),
                        pc=p["pc"],
                        opcode=p["opcode"],
                        dispatch_tick=str(event["clock"]["tick"]),
                    )
                    if fixture:
                        dest, buffers = struct.unpack_from(
                            "<II", bytes.fromhex(p["gpr_le"]), 4 * 4
                        )
                        offset = e["guest_address"] - dest
                        assert 0 <= offset < 16 * buffers and offset % 16 == 0
                    direct += 1
    assert not calls and direct > 0
    return count, direct


def debug(w, op, args, error=False):
    return w.call(
        "debug",
        dict(
            operation=op,
            known_capability_revision=w.call("status")["capability_revision"],
            arguments=args,
        ),
        error=error,
    )


def poll_queue(w, cursor, words, *, error=False, **changes):
    plan = dict(
        generation=cursor["generation"],
        clock_epoch=cursor["clock_epoch"],
        after_sequence=cursor["last_sequence"],
        entries=words,
    )
    return debug(w, "queue_input_poll_replay", {**plan, **changes}, error)


def check_replay(w, save, folder, mode, samples):
    buttons(w, "b")
    w.call("load_state", dict(path=str(save)))

    def read():
        return debug(w, "read_input_polls", {})

    selector = int(mode == "timer")
    words = [
        dict(selector=selector, controller_word=n)
        for n in (
            0x4000,
            0x80,
            0,
            0x2010,
            1,
            8,
            0x100,
            0x200,
            0x40,
            0x8000,
            0x20,
            0x1000,
        )[:samples]
    ]
    assert len(words) == samples
    start = read()
    poll_queue(w, start, words, error=True, generation="old")
    poll_queue(w, start, words, error=True, clock_epoch=start["clock_epoch"] + 1)
    poll_queue(w, start, words, error=True, after_sequence=start["last_sequence"] + 1)
    poll_queue(w, start, [dict(selector=2, controller_word=0)], error=True)
    poll_queue(w, start, [dict(selector=selector, controller_word=4)], error=True)
    poll_queue(w, start, words[:1] * 1025, error=True)
    poll_queue(w, start, words)
    poll_queue(w, start, words, error=True)
    poll_queue(w, start, [], error=True, after_sequence=start["last_sequence"] + 1)
    assert read()["replay_remaining"] == len(words)
    # A CPU-only recorder must refuse the pending input before aligning to its opening VBlank.
    refusal = debug(
        w,
        "record_window",
        dict(
            frames=1,
            origin="next_frame_boundary",
            output_root=str(folder),
            require_repeatable=True,
            event_classes=[
                "frame_boundary",
                "psp_allegrex_instruction",
                "psp_allegrex_instruction_fence",
                "frame_completed",
            ],
        ),
        error=True,
    )
    assert "Controller replay is pending" in json.dumps(refusal)
    assert read()["last_sequence"] == start["last_sequence"]
    assert (
        poll_queue(w, start, [])["queued"] == 0
        and read()["replay_status"] == "cancelled"
    )
    assert poll_queue(w, start, words)["queued"] == samples
    step(w, 4)
    page = read()
    assert page["replay_status"] == "completed" and page["replay_remaining"] == 0
    assert page["replay_consumed"] == samples and all(
        e["replayed"] and e["native_word"] == CIRCLE for e in page["entries"]
    )
    assert [e["controller_word"] for e in page["entries"]] == [
        w["controller_word"] for w in words
    ]
    rows = check_copies(w, state(w)[1])
    applied = {
        e["buttons"] ^ (0xFFFFFFFF if e["negative"] else 0)
        for e in rows
        if "guest_address" in e and e["sample_sequence"] is not None
    }
    assert len(applied) >= 2 and applied <= {e["controller_word"] for e in words}
    poll_queue(w, page, [dict(selector=1 - selector, controller_word=0)])
    step(w, 1)
    mismatch = read()
    assert (
        mismatch["replay_status"] == "selector_mismatch"
        and mismatch["replay_consumed"] == 0
    )
    assert all(
        e["controller_word"] == CIRCLE and not e["replayed"]
        for e in mismatch["entries"]
        if e["sequence"] > page["last_sequence"]
    )
    poll_queue(w, mismatch, words * 2)
    step(w, 1)
    assert 0 < read()["replay_remaining"] < 2 * samples
    w.call("load_state", dict(path=str(save)))
    fresh = read()
    assert (
        fresh["clock_epoch"] != mismatch["clock_epoch"]
        and fresh["replay_status"] == "idle"
    )
    poll_queue(w, mismatch, [], error=True)
    step(w, 1)
    assert all(
        e["controller_word"] == CIRCLE and not e["replayed"] for e in read()["entries"]
    )
    return rows


def run(args, folder, mode):
    folder.mkdir()
    rom, save = folder / "pad.prx", folder / "source/pad.ppst"
    subprocess.run(
        [
            sys.executable,
            ROOT / "_tests/native/psp-dispatch-fixture.py",
            "--source",
            args.source,
            "--output",
            rom,
            "--controller",
            mode,
        ],
        check=True,
    )
    with launch(folder / "source", rom, args.bin) as w:
        regs, _ = state(w)
        # 4 setup instructions, then the VBlank argument and two-word call.
        pc = regs["cpu.pc"] + 7 * 4
        buttons(w, "a", "left")
        bp = w.call(
            "set_breakpoint",
            dict(kind="exec", memory_type="main", start=pc, end=pc, pause_on_hit=True),
        )
        for _ in range(5):
            step(w, 2)
            parked, history = state(w)
            if parked["cpu.pc"] == pc:
                if any(e["kind"].endswith("_sample") for e in history["entries"]):
                    break
                w.call("step", dict(unit="instructions", count=1))
        w.call("clear_breakpoint", dict(id=bp["id"]))
        regs, before = state(w)
        assert regs["cpu.pc"] == pc and before["entries"][-1]["buttons"] == CROSS_LEFT
        w.call("save_state", dict(path=str(save)))
        assert state(w) == (regs, before)
    restored = []
    replays = []
    saved_sha = sha(save)
    for i in range(2):
        directory = folder / f"restore-{i}"
        with launch(directory, rom, args.bin) as w:
            staged = stage_psp_save(directory, save, saved_sha)
            buttons(w, "b")
            w.call("load_state", dict(path=str(staged)))
            regs2, initial = state(w)
            assert regs2 == regs and not initial["entries"]
            step(w, 4)
            _, h = state(w)
            rows = check_copies(w, h)
            inherited = [
                e for e in rows if e["kind"] == "peek" and e["sample_sequence"] is None
            ]
            assert any(
                e["buttons"] == CROSS_LEFT and not e["negative"] for e in inherited
            )
            assert any(
                e["buttons"] == CROSS_LEFT ^ 0xFFFFFFFF and e["negative"]
                for e in inherited
            )
            new = [e for e in rows if e["kind"].endswith("_sample")]
            assert new and all(
                e["kind"] == mode + "_sample" and e["buttons"] == CIRCLE for e in new
            )
            assert any(e["kind"] == "read" for e in rows) and any(
                e["kind"] == "wake_read" for e in rows
            )
            restored.append(rows)
            if i == 0:
                count, direct = compare_dispatch(w, directory, args.bin, h)
                step(w, 48)
                _, dense = state(w)
                assert int(dense["first_retained"]) > 0
                check_copies(w, dense)
                check_page(w, dense, mode)
                print(
                    mode,
                    "4 frames",
                    len(new),
                    "samples",
                    len(rows) - len(new),
                    "copies;",
                    "retained 64 of",
                    dense["events"],
                    "matched syscall copies",
                    direct,
                    "in",
                    count,
                    "instructions",
                    flush=True,
                )
            replays.append(check_replay(w, staged, directory, mode, len(new)))
    assert restored[0] == restored[1] and replays[0] == replays[1]
    print(mode, "independent per-sample replays matched guest RAM", flush=True)


def retail(args, folder):
    with launch(folder, args.game, args.bin) as w:
        step(w, args.game_frame)
        _, before = state(w)
        frame = w.call("status")["frame"]
        save = folder / "game.ppst"
        w.call("save_state", dict(path=str(save)))
        count, direct = compare_dispatch(
            w, folder, args.bin, before, frames=2, fixture=False
        )
        print(
            "game",
            frame,
            "through",
            frame + 2,
            count,
            "instructions,",
            direct,
            "syscall copies",
            flush=True,
        )

        w.call("load_state", dict(path=str(save)))
        cursor = debug(w, "read_input_polls", {})
        words = [dict(selector=0, controller_word=word) for word in (0x80, 0x20)]
        poll_queue(w, cursor, words)
        step(w, 2)
        page = debug(w, "read_input_polls", {})
        assert page["replay_status"] == "completed"
        assert [e["controller_word"] for e in page["entries"]] == [0x80, 0x20]
        history = state(w)[1]
        copies = [
            e
            for e in history["entries"]
            if "guest_address" in e and e["sample_sequence"] is not None
        ]
        assert copies
        for e in copies:
            expected = words[int(e["sample_sequence"]) - 1]["controller_word"]
            assert e["buttons"] == expected ^ (0xFFFFFFFF if e["negative"] else 0)
        print(
            "game replay,", len(copies), "guest copies from injected slots", flush=True
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source", type=Path, default=ROOT / "adapters/ppsspp/work/ppsspp"
    )
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument(
        "--game", type=Path, help="also compare controller copies in a game image"
    )
    parser.add_argument(
        "--game-frame", type=int, default=11, help="first game VBlank to compare"
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        for mode in ("vblank", "timer"):
            run(args, base / mode, mode)
        if args.game:
            retail(args, base / "game")
