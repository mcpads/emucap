#!/usr/bin/env python3
"""Replay signed stick and button bytes through Joybus, SI DMA and guest RDRAM."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import time

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

CODE, COMMAND, RESULT = 0x50000, 0x51000, 0x52000
MOVIE = [0x817F3280, 0xA6250840, 0x7F800105]
BASELINE = 0xE31D0010  # start, stick_x=29, stick_y=-29


def imm(op, rt, rs, n):
    return (op << 26) | (rs << 21) | (rt << 16) | (n & 0xFFFF)


def address(rt, value):
    return [imm(15, rt, 0, value >> 16), imm(13, rt, rt, value)]


def bytes_for(words):
    return b"".join(w.to_bytes(4, "big") for w in words)


def guest(read_count):
    # s0=SI MMIO, s1=RDRAM physical DMA address, s2=PIF address,
    # s3=uncached command buffer, s4=uncached output slots, s5=remaining reads.
    code = [0x40806000, 0, 0]  # MTC0 zero,Status; run the isolated guest without IRQs.
    for reg, value in [
        (16, 0xA4800000),
        (17, COMMAND),
        (18, 0x1FC007C0),
        (19, 0xA0000000 | COMMAND),
        (20, 0xA0000000 | RESULT),
    ]:
        code.extend(address(reg, value))
    code += [imm(9, 21, 0, read_count)]
    loop = len(code)

    def wait_dma():
        start = len(code)
        code.extend(
            [
                imm(35, 8, 16, 0x18),
                imm(12, 8, 8, 1),
                imm(5, 8, 0, start - (len(code) + 3)),
                0,
            ]
        )
        code.append(imm(43, 0, 16, 0x18))  # clear SI interrupt

    code.extend(
        [imm(9, 8, 0, 1), imm(40, 8, 19, 63), imm(43, 17, 16, 0), imm(43, 18, 16, 0x10)]
    )
    wait_dma()
    code.extend([imm(43, 17, 16, 0), imm(43, 18, 16, 4)])
    wait_dma()
    for i in range(4):
        code.extend([imm(36, 8, 19, 3 + i), imm(40, 8, 20, i)])
    code.extend([imm(9, 20, 20, 4), imm(9, 21, 21, -1)])
    code.extend([imm(5, 21, 0, loop - (len(code) + 1)), 0])
    end = (0x80000000 | CODE) + 4 * len(code)
    code.extend([imm(4, 0, 0, -1), 0])
    return bytes_for(code), end


def verify(out, rom=None):
    out.mkdir(parents=True, exist_ok=False)
    if rom is None:
        (rom,) = (ROOT / "adapters/mupen64plus/work").glob("*/test/m64p_test_rom.v64")
    rom = rom.resolve(strict=True)
    w = Witness(
        out,
        dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_EMU_HOME=str(out / "home"),
            EMUCAP_PORT=str(free_port()),
        ),
    )
    launch = None
    runs = []
    program, stop_pc = guest(len(MOVIE) + 1)

    def write(addr, data):
        return w.call(
            "write_memory", dict(memory_type="rdram", address=addr, hex=data.hex())
        )

    def operation(method, args, error=False):
        return w.call(
            "debug",
            dict(operation=method, arguments=args, known_capability_revision=revision),
            error=error,
        )

    def install(program, stop_pc, read_count):
        initial = w.call("get_state")["execution_context"]["address_translation"][
            "physical_address"
        ]
        assert initial is not None and not CODE - 64 <= initial < RESULT + 64
        write(initial, bytes_for(address(8, 0x80000000 | CODE) + [0x01000008, 0]))
        write(CODE, program)
        command = bytearray(64)
        command[:8] = bytes([1, 4, 1, 0, 0, 0, 0, 0xFE])
        command[-1] = 1
        write(COMMAND, command)
        for offset in range(0, 4 * read_count, 4096):
            write(RESULT + offset, bytes(min(4096, 4 * read_count - offset)))
        operation(
            "set_input", dict(buttons=["start"], axes={"stick_x": 29, "stick_y": -29})
        )
        return w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="cpu",
                start=stop_pc,
                end=stop_pc,
                pause_on_hit=True,
            ),
        )

    def finish(bp, stop_pc):
        w.call("resume")
        deadline = time.monotonic() + 30
        while w.call("status")["state"] != "frozen":
            if time.monotonic() > deadline:
                w.call("pause")
                raise RuntimeError(
                    (
                        "synthetic guest did not reach its terminal PC",
                        w.call("get_state"),
                    )
                )
            time.sleep(0.02)
        assert w.call("get_state")["state"]["pc"] == stop_pc
        w.call("clear_breakpoint", {"id": bp["id"]})

    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(system="n64", content_path=str(rom), display=False, sound=False),
        )
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        saved = str(out / "base.state")
        w.call("save_state", {"path": saved})
        for iteration in range(2):
            w.call("load_state", {"path": saved})
            status = w.call("status")
            revision = status["capability_revision"]
            bp = install(program, stop_pc, len(MOVIE) + 1)
            origin = operation("read_input_polls", {})
            epoch, cursor = origin["clock_epoch"], origin["last_sequence"]
            params = dict(
                generation=launch["launch_id"],
                clock_epoch=epoch,
                after_sequence=cursor,
                entries=[dict(selector=1, controller_word=w) for w in MOVIE],
            )
            if iteration == 0:
                for wrong in [
                    dict(generation="foreign"),
                    dict(clock_epoch=epoch + 1),
                    dict(after_sequence=cursor + 1),
                    dict(entries=[dict(selector=2, controller_word=0)]),
                    dict(entries=[dict(selector=1, controller_word=0xC000)]),
                ]:
                    operation(
                        "queue_input_poll_replay", dict(params, **wrong), error=True
                    )
                operation("queue_input_poll_replay", params)
                operation("queue_input_poll_replay", dict(params, entries=[]))
                assert operation("read_input_polls", {})["replay_status"] == "cancelled"
            q = operation("queue_input_poll_replay", params)
            operation("queue_input_poll_replay", params, error=True)
            operation("set_input", dict(buttons=["a"]), error=True)
            finish(bp, stop_pc)
            history = operation(
                "read_input_polls", {"after_sequence": cursor, "limit": 4}
            )
            entries = history["entries"]
            assert history["replay_status"] == "completed" and history[
                "replay_consumed"
            ] == len(MOVIE)
            assert history["replay_remaining"] == history["dropped_before_cursor"] == 0
            assert [e["sequence"] for e in entries] == list(
                range(cursor + 1, cursor + 5)
            )
            assert [e["clock_epoch"] for e in entries] == [epoch] * 4
            assert all(
                e["clock"]["valid"]
                and e["clock"]["domain"] == "mupen64plus.committed_count"
                for e in entries
            )
            ticks = [e["clock"]["value"] for e in entries]
            assert all(a < b for a, b in zip(ticks, ticks[1:]))
            assert [e["controller_word"] for e in entries] == MOVIE + [BASELINE]
            assert [e["replay_index"] for e in entries] == [0, 1, 2, None]
            assert [e["replay_id"] for e in entries] == [q["replay_id"]] * 3 + [None]
            expected = b"".join(v.to_bytes(4, "little") for v in MOVIE + [BASELINE])
            seen = w.call(
                "read_memory", dict(memory_type="rdram", address=RESULT, length=16)
            )["hex"]
            assert bytes.fromhex(seen) == expected
            runs.append(
                dict(origin=origin, queue=q, history=history, guest_result=seen)
            )
        assert runs[0]["origin"]["clock_epoch"] != runs[1]["origin"]["clock_epoch"]
        assert runs[0]["history"]["last_sequence"] == runs[1]["origin"]["last_sequence"]
        assert [e["clock"]["value"] for e in runs[0]["history"]["entries"]] == [
            e["clock"]["value"] for e in runs[1]["history"]["entries"]
        ]
        # Restore with outstanding input. The native epoch must prevent it from
        # appearing in the restored guest, even if no new poll has happened yet.
        old = runs[-1]["history"]
        operation(
            "queue_input_poll_replay",
            dict(
                generation=launch["launch_id"],
                clock_epoch=old["clock_epoch"],
                after_sequence=old["last_sequence"],
                entries=[dict(selector=1, controller_word=MOVIE[0])],
            ),
        )
        w.call("load_state", {"path": saved})
        revision = w.call("status")["capability_revision"]
        fresh = operation("read_input_polls", {})
        assert fresh["clock_epoch"] != old["clock_epoch"]
        assert (
            fresh["replay_status"] == "epoch_changed" and fresh["replay_remaining"] == 0
        )
        assert fresh["replay_consumed"] == 0
        overflow_count = 4096 + 8
        overflow_program, overflow_pc = guest(overflow_count)
        bp = install(overflow_program, overflow_pc, overflow_count)
        finish(bp, overflow_pc)
        overflow = operation(
            "read_input_polls", {"after_sequence": fresh["last_sequence"], "limit": 2}
        )
        assert (
            overflow["dropped_before_cursor"] == 8
            and overflow["last_sequence"] == fresh["last_sequence"] + overflow_count
        )
        assert overflow["first_available"] == fresh["last_sequence"] + 9
        assert all(
            e["controller_word"] == BASELINE and not e["replayed"]
            for e in overflow["entries"]
        )
        # Confirm the guest copied the first and last response bytes as well as
        # the native PIF producer counting the intervening acquisitions.
        for offset in (0, 4 * (overflow_count - 1)):
            word = w.call(
                "read_memory",
                dict(memory_type="rdram", address=RESULT + offset, length=4),
            )["hex"]
            assert bytes.fromhex(word) == BASELINE.to_bytes(4, "little")
        (out / "receipt.json").write_text(
            json.dumps(
                dict(
                    system="n64",
                    launch_id=launch["launch_id"],
                    host_build=launch["host_build"],
                    guest_code_sha256=hashlib.sha256(program).hexdigest(),
                    rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
                    runs=runs,
                    overflow=overflow,
                    post_load_replay_status=fresh["replay_status"],
                ),
                indent=2,
            )
        )
    finally:
        if launch and launch.get("launch_id"):
            w.call("stop", {"launch_id": launch["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--test-rom", type=Path, help="Path to Mupen64Plus m64p_test_rom.v64")
    args = parser.parse_args()
    verify(args.output.resolve(), args.test_rom)
