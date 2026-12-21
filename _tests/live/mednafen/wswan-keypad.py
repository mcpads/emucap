"""Replay guest keypad latches, restore between OUT and IN, and verify the bytes in RAM."""

import argparse
from contextlib import contextmanager
from pathlib import Path
import sys
import tempfile

from host_identity import ROOT, host_environment, verify_launch
from state_sections import StateSections

sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

SELECTORS = [2, 2, 4, 7, 0, 8]
WORDS = [0x21, 0x28, 0x4A, 0x75, 0, 0x80]


def cartridge(path):
    rom = bytearray(128 * 1024)
    rom[-16:-11] = bytes.fromhex("ea 0000 00f0")
    code = bytearray.fromhex("31c0 8ed8")  # DS = 0
    addresses = []
    for i, selector in enumerate(SELECTORS):
        code.extend([0xB0, selector << 4])
        addresses.append(0xF0000 + len(code))
        code.extend([0xE6, 0xB5])  # OUT $B5, AL
        for j in range(2):
            code.extend([0xE4, 0xB5, 0xA2, i * 2 + j, 1])
    # Stress the 1024-entry ring using all three groups and no extra RAM writes.
    code.extend(bytes.fromhex("b020 e6b5 b010 e6b5 b040 e6b5 b070 e6b5 ebee"))
    rom[0x10000 : 0x10000 + len(code)] = code
    rom[-2:] = (sum(rom[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(rom)
    return addresses


@contextmanager
def launch(args, folder, rom):
    folder.mkdir()
    w = Witness(
        folder,
        host_environment(
            args.binary,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_PORT=str(free_port()),
        ),
        args.bin / "emucap-mcp",
    )
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system="wswan",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        try:
            verify_launch(session, args.binary)
            yield w
        finally:
            w.call("stop", dict(launch_id=session["launch_id"]))
    finally:
        w.process.close()


def cursor(w, boundary="guest_write_port_b5"):
    status = w.call("status")
    assert status["input_poll_capability"]["boundary"] == boundary, status

    def debug(op, params, error=False):
        return w.call(
            "debug",
            dict(
                known_capability_revision=status["capability_revision"],
                operation=op,
                arguments=params,
            ),
            error=error,
        )

    return debug


def plan(debug, page, selectors, words, error=False):
    return debug(
        "queue_input_poll_replay",
        dict(
            generation=page["generation"],
            clock_epoch=page["clock_epoch"],
            after_sequence=page["last_sequence"],
            entries=[
                dict(selector=s, controller_word=v)
                for s, v in zip(selectors, words, strict=True)
            ],
        ),
        error=error,
    )


def run(args, folder):
    rom = folder / "latches.ws"
    addresses = cartridge(rom)
    saved = folder / "source" / "after-first-out.mcs"

    def step(w, count):
        w.call("step", dict(unit="instructions", count=count))

    def ram(w):
        return bytes.fromhex(
            w.call(
                "read_memory", dict(memory_type="physical", address=0x100, length=12)
            )["hex"]
        )

    def cpu(w):
        state = w.call("get_state")
        regs = {
            key.rsplit(".", 1)[-1]: value
            for key, value in state["state"].items()
            if key.rsplit(".", 1)[-1]
            in (
                "AX",
                "CX",
                "DX",
                "BX",
                "SP",
                "BP",
                "SI",
                "DI",
                "ES",
                "CS",
                "SS",
                "DS",
                "IP",
                "PSW",
            )
        }
        assert len(regs) == 14
        return regs, state["processor_observation"]["clock"]["value"]

    def check(rows, start):
        assert [r["selector"] for r in rows] == SELECTORS[start:], rows
        assert [r["pc"] for r in rows] == addresses[start:]
        assert [r["native_word"] for r in rows] == [s << 4 for s in SELECTORS[start:]]
        assert [r["controller_word"] for r in rows] == WORDS[start:]
        assert all(r["replayed"] and r["opcode"] == 0xE6 for r in rows)
        assert all(
            a["cpu_ordinal"] < b["cpu_ordinal"] and a["clock"] < b["clock"]
            for a, b in zip(rows, rows[1:])
        )

    with launch(args, folder / "source", rom) as w:
        d = cursor(w)
        page = d("read_input_polls", {})
        assert page["last_sequence"] == 0
        assert "fixed keypad" in str(plan(d, page, [4], [0x41], True))
        plan(d, page, SELECTORS, WORDS)
        assert "already active" in str(plan(d, page, [2], [0x21], True))
        # The data watchpoint also runs Mednafen's speculative instruction decoder.
        w.call(
            "set_breakpoint",
            dict(
                kind="write",
                memory_type="physical",
                start=0x812,
                end=0x812,
                pause_on_hit=False,
            ),
        )
        step(w, 5)  # far jump, XOR, MOV DS, MOV AL, OUT
        first = d("read_input_polls", {})
        assert first["last_sequence"] == 1 and first["replay_remaining"] == 5, first
        w.call("save_state", dict(path=str(saved)))
        decoded = StateSections(saved.read_bytes())
        memory = decoded.sections["MEMR"]
        assert memory["ButtonWhich"] == bytes([2]) and memory[
            "ButtonReadLatch"
        ] == bytes([1])
        order = "big" if decoded.big_endian else "little"
        ip = int.from_bytes(decoded.sections["V30"]["IP"], order)
        assert ip == addresses[0] - 0xF0000 + 2
        assert rom.read_bytes()[0x10000 + ip : 0x10002 + ip] == bytes.fromhex("e4b5")
        assert d("read_input_polls", {}) == first
        original, tick = cpu(w)
        v30 = decoded.sections["V30"]
        for field, names in (
            ("regs", "AX CX DX BX SP BP SI DI"),
            ("sregs", "ES CS SS DS"),
        ):
            values = v30[field]
            assert [
                int.from_bytes(values[i : i + 2], order)
                for i in range(0, len(values), 2)
            ] == [original[n] for n in names.split()]
        assert original["IP"] == ip and original["PSW"] == int.from_bytes(
            v30["PSW"], order
        )
        assert tick == int.from_bytes(v30["v30mz_timestamp"], order)
        step(w, 1)
        successor, after = cpu(w)
        assert (
            successor["IP"] == ip + 2
            and successor["AX"] & 255 == WORDS[0]
            and after > tick
        )
        step(w, 33)
        rows = d("read_input_polls", {})["entries"]
        check(rows, 0)
        expected = bytes(v for v in WORDS for _ in range(2))
        assert ram(w) == expected, ram(w).hex()
        reference = [
            (r["pc"], r["controller_word"], r["clock"] - rows[1]["clock"])
            for r in rows[1:]
        ]
    with launch(args, folder / "restore", rom) as w:
        d = cursor(w)
        initial = d("read_input_polls", {})
        plan(d, initial, [2], [0x2F])
        w.call("load_state", dict(path=str(saved)))
        d = cursor(w)
        page = d("read_input_polls", {})
        assert (
            page["clock_epoch"] != initial["clock_epoch"]
            and page["last_sequence"] == page["replay_remaining"] == 0
        )
        assert "cursor" in str(plan(d, initial, [], [], True))
        plan(d, page, SELECTORS[1:], WORDS[1:])
        assert cpu(w) == (original, tick)
        step(w, 1)
        assert cpu(w) == (successor, after)
        step(w, 33)
        page = d("read_input_polls", {})
        rows = page["entries"]
        check(rows, 1)
        assert [
            (r["pc"], r["controller_word"], r["clock"] - rows[0]["clock"]) for r in rows
        ] == reference
        assert ram(w) == expected
        plan(d, page, [4], [0x42])
        w.call("step", dict(unit="frames", count=1))
        page = d("read_input_polls", dict(limit=16))
        assert (
            page["last_sequence"] > 1024
            and page["dropped_before_cursor"] == page["last_sequence"] - 1024
        ), page
        assert (
            page["entries"][0]["sequence"] == page["first_available"]
            and len(page["entries"]) == 16
        )
        assert page["mismatch_sequence"] == 6 and page["replay_remaining"] == 0
        assert all(
            r["native_word"] == r["controller_word"] == (r["selector"] << 4)
            and not r["replayed"]
            for r in page["entries"]
        )
        d("set_input", dict(buttons=["x1", "y2", "b"]))
        w.call("step", dict(unit="frames", count=2))
        physical = d("read_input_polls", dict(limit=16))["entries"]
        responses = {1: 0x12, 2: 0x21, 4: 0x48, 7: 0x7B}
        assert {r["selector"] for r in physical} == responses.keys()
        assert all(
            r["native_buttons"] == 0x421
            and r["native_word"] == r["controller_word"] == responses[r["selector"]]
            and not r["replayed"]
            for r in physical
        ), physical
        print(
            "RAM",
            expected.hex(),
            "retained 1024 of",
            page["last_sequence"],
            "latches",
            flush=True,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-ws-keypad-") as folder:
        run(args, Path(folder))
