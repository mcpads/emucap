"""Clock the digital PSX pad through SIO and check its replay against guest RAM."""

import argparse
import importlib
from pathlib import Path
import struct
import tempfile

from host_identity import ROOT

save = importlib.import_module("psx-save-first-dispatch")
keypad = importlib.import_module("wswan-keypad")
cop = save.cop

# Each word is a wire response, low byte first. Bits 1 and 2 are unused.
WORDS = [0xD7EE, 0xFF7F, 0x7FBF]
RAM = 0x1000
SERIAL = 0xBF801040


def fixture(root, dense=False, gated=False, idle_divisions=1):
    exe, firmware, _ = importlib.import_module("psx-instruction-recording").fixture(
        root
    )
    bios = bytearray(512 * 1024)
    main = cop.imm(16, SERIAL) + cop.imm(17, 0xA0000000 + RAM)
    result = 0
    locations = {}

    def imm(reg, val):
        main.append(0x24000000 | reg << 16 | val)

    def store(op, r, base, off):
        main.append(op | base << 21 | r << 16 | off)

    def half(off, val):
        imm(8, val)
        store(0xA4000000, 8, 16, off)

    def byte(tx):
        nonlocal result
        imm(8, tx)
        store(0xA0000000, 8, 16, 0)
        if tx == 0x42 and not dense and "partial" not in locations:
            main.extend([0] * 26)
            main.extend([0x96090004, 0])  # Read status to synchronize SIO at this PC.
            locations["partial"] = cop.BASE + len(main) * 4
        wait = len(main)
        if gated:
            main.extend([0x0022001B, 0x00001812] * 6)  # Wait on the modeled divider.
        main.extend([0x96090004, 0, 0x31290002])  # LHU status, load delay, RX ready.
        main.extend([0x11200000 | ((wait - len(main) - 1) & 65535), 0])
        main.extend(
            [0x920A0000, 0]
        )  # Reading DATA arms the receiver for the next transfer.
        store(0xA0000000, 10, 17, result)
        result += 1

    def exchange(tx, port=0):
        half(10, 0)
        half(
            10, 3 | (port << 13)
        )  # TX enable + selected/DTR. RX starts with the TX write.
        for b in tx:
            byte(b)
            if b == 0x42:
                locations.setdefault("accepted", cop.BASE + len(main) * 4)
        half(10, 0)

    if gated:
        # Park on a guest RAM flag until the first full frame boundary.
        main.extend([0x2401000D, 0x24020007])  # DIVU arguments.
        main.extend([0x0022001B, 0x00001812, 0x92280200, 0, 0x1100FFFB, 0])
        # Put the frame boundary between the low and high reply bytes.
        main.extend([0x0022001B, 0x00001812] * 120)
    half(10, 0x40)
    half(8, 1)
    half(14, 222 if gated else 48)
    main.extend(
        [0x920A0000, 0]
    )  # Prime ReceivePending once before the first DATA write.
    if dense:
        for _ in range(70):
            exchange([1, 0x42, 0, 0, 0])
    else:
        exchange([1, 0x42, 0, 0, 0])
        exchange([1, 0x43, 0])  # Unsupported command.
        exchange([1, 0x42])  # Deselect after sampling without shifting the buttons.
        exchange([1, 0x42, 0, 0, 0])
        exchange([1, 0x42, 0, 0, 0], 1)
    imm(8, 0xA5)
    store(0xA0000000, 8, 17, result)
    main += [0x2401000D, 0x24020007]
    idle = len(main)
    main.extend([0x0022001B, 0x00001812] * (6 if gated else idle_divisions))
    main.extend([0x10000000 | ((idle - len(main) - 1) & 65535), 0])
    program = struct.pack(f"<{len(main)}I", *main)
    if gated:
        # Mednafen installs its PS-X EXE boot hook at BIOS offset 0x6990.
        # Keep the long serial workload outside the boot hook.
        struct.pack_into(
            "<II", bios, 0, 0x08000000 | ((cop.BASE + 0x10000) >> 2 & 0x3FFFFFF), 0
        )
        bios[0x10000 : 0x10000 + len(program)] = program
    else:
        bios[: len(program)] = program
    # The same position-independent program can run from a PS-X EXE after BIOS startup.
    header = bytearray(exe.read_bytes()[:2048])
    size = (len(program) + 2047) & ~2047
    struct.pack_into("<I", header, 0x1C, size)
    exe.write_bytes(header + program.ljust(size, b"\0"))
    for f in firmware.glob("*.bin"):
        f.write_bytes(bios)
    return exe, firmware, result, locations


def guest(w, count):
    return bytes.fromhex(
        w.call("read_memory", dict(memory_type="ram", address=RAM, length=count))["hex"]
    )


def plan(d, page, words, *, error=False):
    return keypad.plan(d, page, [0x42] * len(words), words, error)


def observations(w):
    h = w.call("get_state")["psx_direct_pad_serial"]
    assert h["valid"] and h["domain"] == "psx.cpu_clock" and h["epoch"] > 0
    assert h["first_retained"] == max(0, h["count"] - h["capacity"])
    rows = h["events"]
    assert [r["index"] for r in rows] == list(range(h["first_retained"], h["count"]))
    assert all(r["edge_tick"] <= r["service_tick"] for r in rows)
    assert all(
        a["edge_tick"] < b["edge_tick"]
        and a["next_cpu_ordinal_at_service"] <= b["next_cpu_ordinal_at_service"]
        for a, b in zip(rows, rows[1:])
    )
    return rows


def expected(word):
    return bytes([0xFF, 0x41, 0x5A, word & 255, word >> 8])


def park(w, pc):
    bp = w.call(
        "set_breakpoint",
        dict(kind="exec", memory_type="cpu", start=pc, end=pc, pause_on_hit=True),
    )
    w.call("step", dict(unit="frames", count=1))
    w.call("clear_breakpoint", dict(id=bp["id"]))
    assert w.call("get_state")["state"]["g0.PC"] == pc


def run(args, root):
    exe, fw, n, locations = fixture(root)
    snapshot = root / "after-command.mcs"
    partial = root / "partial-command.mcs"
    with save.launch(args, root / "source", exe, fw) as w:
        d = keypad.cursor(w, "sio_final_bit_of_command_42")
        cap = w.call("status")["input_poll_capability"]
        assert cap["domain"] == "psx_direct_pad_poll" and cap["selector"] == 0x42
        page = d("read_input_polls", {})
        assert page["last_sequence"] == 0 and not page["entries"]
        assert "invalid digital" in str(plan(d, page, [0], error=True))
        plan(d, page, WORDS)
        assert "already active" in str(plan(d, page, WORDS, error=True))
        park(w, locations["partial"])
        midway = d("read_input_polls", {})
        assert midway["last_sequence"] == 0 and midway["replay_remaining"] == 3
        w.call("save_state", dict(path=str(partial)))
        raw = save.StateSections(partial.read_bytes())
        order = "big" if raw.big_endian else "little"
        bits = int.from_bytes(raw.sections["FIOP0_Gamepad"]["bitpos"], order)
        assert 0 < bits < 8 and bits == int.from_bytes(
            raw.sections["FIO"]["TransmitBitCounter"], order
        )
        park(w, locations["accepted"])
        page = d("read_input_polls", {})
        assert page["last_sequence"] == 1 and page["replay_remaining"] == 2, page
        w.call("save_state", dict(path=str(snapshot)))
        w.call("step", dict(unit="frames", count=1))
        page = d("read_input_polls", {})
        assert [r["controller_word"] for r in page["entries"]] == WORDS
        assert all(r["replayed"] and r["native_word"] == 65535 for r in page["entries"])
        assert not page["replay_remaining"]
        rows = observations(w)
        data = guest(w, n + 1)
        assert (
            data
            == expected(WORDS[0])
            + b"\xff\x41\xff\xff\x41"
            + expected(WORDS[2])
            + expected(65535)
            + b"\xa5"
        ), data.hex()
        assert [r["pad_tx"] for r in rows] == list(data[:-1])
        assert [
            r["queued_buttons_reply"]
            for r in rows
            if r["buttons"] is not None and r["port"] == 0
        ] == WORDS
        assert [
            r["replayed"] for r in rows if r["buttons"] is not None and r["port"] == 1
        ] == [False]
        first_page = d("read_input_polls", dict(limit=1))
        assert (
            first_page["next_sequence"] == 1
            and len(d("read_input_polls", dict(after_sequence=1))["entries"]) == 2
        )
    with save.launch(args, root / "restore", exe, fw) as w:
        d = keypad.cursor(w, "sio_final_bit_of_command_42")
        w.call("load_state", dict(path=str(snapshot)))
        fresh = d("read_input_polls", {})
        assert fresh["last_sequence"] == fresh["replay_remaining"] == 0
        assert "cursor" in str(plan(d, page, WORDS, error=True))
        plan(d, fresh, [0xBFFF, 0xFFEF])
        w.call("step", dict(unit="frames", count=1))
        restored = guest(w, n + 1)
        assert (
            restored
            == expected(WORDS[0])
            + b"\xff\x41\xff\xff\x41"
            + expected(0xFFEF)
            + expected(65535)
            + b"\xa5"
        ), restored.hex()
        rows = observations(w)
        assert [r["pad_tx"] for r in rows[:3]] == list(expected(WORDS[0])[2:])
        assert all(r["buttons"] is None for r in rows[:3])
        print(
            "serial bytes",
            n,
            "source",
            data.hex(),
            "restored",
            restored.hex(),
            flush=True,
        )

    with save.launch(args, root / "partial", exe, fw) as w:
        w.call("load_state", dict(path=str(partial)))
        d = keypad.cursor(w, "sio_final_bit_of_command_42")
        fresh = d("read_input_polls", {})
        assert fresh["last_sequence"] == fresh["replay_remaining"] == 0
        plan(d, fresh, [0xFFEF])
        w.call("step", dict(unit="frames", count=1))
        assert guest(w, n + 1)[:5] == expected(0xFFEF)
        first = observations(w)[0]
        assert (
            first["pad_rx"] == 0x42
            and first["replayed"]
            and first["queued_buttons_reply"] == 0xFFEF
        )
        print("restored command after", bits, "serial bits", flush=True)


def density(args, root):
    root.mkdir()
    exe, fw, n, _ = fixture(root, True)
    with save.launch(args, root / "run", exe, fw) as w:
        d = keypad.cursor(w, "sio_final_bit_of_command_42")
        fresh = d("read_input_polls", {})
        plan(d, fresh, [0xBFFF])
        plan(d, fresh, [])
        d("set_input", dict(buttons=["cross", "left"]))
        w.call("step", dict(unit="frames", count=1))
        page = d("read_input_polls", {})
        assert page["last_sequence"] == 70 and page["dropped_before_cursor"] == 6, page
        assert [r["sequence"] for r in page["entries"]] == list(range(7, 71))
        assert all(
            not r["replayed"] and r["native_word"] == r["controller_word"] == 0xBF7F
            for r in page["entries"]
        )
        assert guest(w, n + 1) == expected(0xBF7F) * 70 + b"\xa5"
        assert len(observations(w)) == 64
        print(
            "polls",
            page["last_sequence"],
            "retained",
            len(page["entries"]),
            "guest bytes",
            n,
            flush=True,
        )


def park_exe_entry(w):
    entry = 0x80010000
    bp = w.call(
        "set_breakpoint",
        dict(
            kind="exec",
            memory_type="cpu",
            start=entry,
            end=entry,
            pause_on_hit=True,
        ),
    )
    for _ in range(20):
        w.call("step", dict(unit="frames", count=30))
        if w.call("get_state")["state"]["g0.PC"] == entry:
            break
    else:
        raise AssertionError("firmware did not reach the generated PS-X EXE")
    w.call("clear_breakpoint", dict(id=bp["id"]))
    return entry


def firmware_boot(args, root):
    root.mkdir()
    exe, _, n, _ = fixture(root)
    with save.launch(args, root / "launch", exe, args.firmware) as w:
        entry = park_exe_entry(w)
        d = keypad.cursor(w, "sio_final_bit_of_command_42")
        start = d("read_input_polls", {})
        plan(d, start, WORDS)
        w.call("step", dict(unit="frames", count=2))
        page = d("read_input_polls", dict(after_sequence=start["last_sequence"]))
        assert [r["controller_word"] for r in page["entries"]] == WORDS
        assert all(r["replayed"] for r in page["entries"])
        data = guest(w, n + 1)
        assert (
            data
            == expected(WORDS[0])
            + b"\xff\x41\xff\xff\x41"
            + expected(WORDS[2])
            + expected(65535)
            + b"\xa5"
        ), data.hex()
        print(
            "firmware EXE",
            hex(entry),
            "prior polls",
            start["last_sequence"],
            "guest",
            data.hex(),
            flush=True,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument(
        "--firmware",
        type=Path,
        help="also boot the generated PS-X EXE through the supplied BIOS directory",
    )
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        run(args, Path(tmp))
        density(args, Path(tmp) / "dense")
        if args.firmware:
            firmware_boot(args, Path(tmp) / "firmware-boot")
