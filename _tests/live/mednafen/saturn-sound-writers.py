#!/usr/bin/env python3
"""Correlate actual Saturn B-bus writes with later 68000 opcode fetches."""
import argparse
from collections import Counter
import hashlib
import importlib
import json
from pathlib import Path
import sys
import tempfile

from host_identity import host_environment, verify_launch
import saturn_vdp_guest as sh

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port, warmup

probe = importlib.import_module("saturn-sound-m68k")
stock = importlib.import_module("saturn-stock-sound")


# (SCU DMA level, byte offset in the sound program, transfer length)
DMA_COPIES = {
    "dma": [(0, 0, 16)],
    "dma1": [(1, 0, 16)],
    "dma2": [(2, 0, 16)],
    "dma-overlap": [(0, 0, 16), (1, 4, 8), (2, 8, 8)],
}


# destination, DMA EX/DI/GA control, entry offset (the second gated word
# is an immediate operand if execution starts at the first word).
SCSP_DMA = {
    "scsp-run": (0x120, 0x3004, 0),
    "scsp-disabled": (0x120, 0x2004, 0),
    "scsp-gated": (0x120, 0x7004, 0),
    "scsp-gated-second": (0x120, 0x7004, 2),
    "scsp-high": (0x70120, 0x3004, 0),
    "scsp-outside": (0x120, 0x3004, 0),
}


def scsp_program(code, mode):
    dest, control, entry_offset = SCSP_DMA[mode]
    code.store(0x25A00000, 0x7FF00, 4)
    code.store(0x25A00004, dest + entry_offset, 4)
    # The SH-2 supplies distinguishable initial opcodes and the stop trailer.
    for i, word in enumerate((0x7001, 0x4E71, 0x4E72, 0x2700)):
        code.store(0x25A00000 + dest + 2 * i, word, 2)
    if entry_offset:
        code.store(0x25A00000 + dest + 4, 0, 2)
        code.store(0x25A00000 + dest + 6, 0x4E72, 2)
        code.store(0x25A00000 + dest + 8, 0x2700, 2)
    dma_dest = dest + 0x80000 if mode == "scsp-outside" else dest
    registers = 0x25B00000
    for address, value in [
        (0x780, 0x7005), (0x782, 0x4E71), (0x412, dma_dest & 0xFFFF),
        (0x414, 0x780 | ((dma_dest >> 4) & 0xF000)), (0x416, control),
    ]:
        code.store(registers + address, value, 2)
    # Independent SH-2 guest reads both committed words before sound-on.
    for i in (0, 2):
        code.load(1, 0x25A00000 + dest + i)
        code.emit(0x6011)  # MOV.W @R1,R0
        code.load(1, 0x26001060 + i)
        code.emit(0x2101)  # MOV.W R0,@R1
    code.store(0x0010001F, 6, 1)
    code.emit(0x001B, 0xAFFD, 0x0009)
    code.finish()


def check_scsp(rows, mode, guest_words):
    dest, control, entry_offset = SCSP_DMA[mode]
    gate = bool(control & 0x4000)
    wrote_ram = bool(control & 0x1000) and mode != "scsp-outside"
    if gate:
        assert guest_words == "00000000"
        expected = [(entry_offset, 0), (entry_offset + 4, 0x4E72)]
    else:
        moveq = 0x7005 if wrote_ram else 0x7001
        assert guest_words == f"{moveq:04x}4e71"
        expected = [(0, moveq), (2, 0x4E71), (4, 0x4E72)]
        assert rows[1]["d"][0] == moveq & 0xff
    assert [(r["pc"] - dest, r["opcode"]) for r in rows] == expected, rows
    for row in rows:
        offset = row["pc"] - dest
        writers = row["ram_byte_writers"]
        assert all(writers) and writers[0] == writers[1]
        w = writers[0]
        if wrote_ram and offset < 4:
            assert w["source"] == 7 and w["sound_address"] == row["pc"]
            assert w["bytes"] == 2 and w["gate"] == gate
            assert w["register_address"] == 0x780 + offset
            assert w["register_value"] == (0x7005 if offset == 0 else 0x4E71)
            assert w["value"] == (0 if gate else w["register_value"])
            assert 0 <= w["scsp_counter"] <= 0xFFFFFFFF
        else:
            assert w["source"] == 1


def fixture(root, mode):
    fw, cue, _, _ = sh.build(root)
    rom = bytearray(fw.read_bytes())
    target = rom.index(sh.MASTER.to_bytes(4, "big"), sh.ENTRY, sh.ENTRY + 0x40)
    rom[target : target + 4] = (0x800).to_bytes(4, "big")
    code = sh.Code(rom, 0x800)
    if mode in SCSP_DMA:
        scsp_program(code, mode)
        fw.write_bytes(rom)
        return fw, cue
    if mode in ("local-rmw", "local-alias", "local-restore", "exception"):
        if mode in ("local-rmw", "local-alias"):
            # Two identical writes from different instructions, then TAS on the
            # next opcode's low byte. The result is MOVEQ #-127,D0.
            layout = {
                0x100: [0x31FC, 0x7001, 0x0120, 0x31FC, 0x7001, 0x0120,
                        0x4AF8, 0x0121, 0x4EF8, 0x0120],
                0x120: [0x7001, 0x4E72, 0x2700],
            }
            if mode == "local-alias":
                layout[0x100] = [
                    0x33FC, 0x7001, 0xFF00, 0x0120, 0x33FC, 0x7001, 0xFF00, 0x0120,
                    0x4AF9, 0xFF00, 0x0121, 0x4EF9, 0xFF00, 0x0120,
                ]
            stack, entry = 0x7FF00, 0x100
        elif mode == "local-restore":
            # Install BRA.S to self, then keep fetching it across a save/load.
            layout = {0x100: [0x31FC, 0x60FE, 0x0120, 0x4EF8, 0x0120], 0x120: [0x4E71]}
            stack, entry = 0x7FF00, 0x100
        else:
            # TRAP #0 pushes return PC $7002. Its low word becomes the opcode
            # at $13e, immediately before the handler's STOP at $140.
            layout = {0x80: [0x0000, 0x013E], 0x140: [0x4E72, 0x2700], 0x7000: [0x4E40]}
            stack, entry = 0x140, 0x7000
        code.store(0x25A00000, stack, 4)
        code.store(0x25A00004, entry, 4)
        for start, program in layout.items():
            for i, word in enumerate(program):
                code.store(0x25A00000 + start + 2 * i, word, 2)
        code.store(0x0010001F, 6, 1)
        code.emit(0x001B, 0xAFFD, 0x0009)
        code.finish()
        fw.write_bytes(rom)
        return fw, cue
    code.store(0x25A00000, 0x7FF00, 4)
    code.store(0x25A00004, 0x100, 4)
    # MOVE.B #7,$109.W; NOP; MOVEQ #7,D0; STOP #$2700.
    # The sound CPU rewrites the low byte of a future opcode to the SAME value.
    words = [0x11FC, 7, 0x109, 0x4E71, 0x7007, 0x4E72, 0x2700, 0]
    for i, word in enumerate(words):
        code.store(0x25A00100 + 2 * i, word, 2)
    if mode in DMA_COPIES:
        for i in range(0, len(words), 2):
            code.store(0x26001200 + 2 * i, words[i] << 16 | words[i + 1], 4)
        for level, start, length in DMA_COPIES[mode]:
            registers = 0x25FE0000 + 0x20 * level
            for offset, value in [
                (0, 0x06001200 + start),
                (4, 0x05A00100 + start),
                (8, length),
                (12, 0x101),
                (20, 7),
                (16, 0x101),
            ]:
                code.store(registers + offset, value, 4)
            # Read the B-bus after each request to service pending work.
            code.load(1, 0x25A00100 + start)
            code.emit(0x6011)
    if mode == "slave":
        code.store(0x0010001F, 2, 1)
        code.emit(0x001B, 0xAFFD, 0x0009)
        code.finish()
        code = sh.Code(rom, sh.SLAVE)
        for i, word in enumerate(words):
            code.store(0x25A00100 + 2 * i, word, 2)
    code.store(0x0010001F, 6, 1)
    code.emit(0x001B, 0xAFFD, 0x0009)
    code.finish()
    fw.write_bytes(rom)
    return fw, cue


def check(row):
    assert row["ram_fetch_order"] > 0
    for lane, writer in enumerate(row["ram_byte_writers"]):
        if writer is None:
            continue
        assert 0 < writer["order"] < row["ram_fetch_order"]
        if writer["source"] in (6, 7):
            if writer["source"] == 6:
                assert writer["sound_tick"] <= row["tick"]
            index = (row["pc"] & 0xFFFFFF) + lane - writer["sound_address"]
        else:
            index = 0x05A00000 + (row["pc"] & 0xFFFFFF) + lane - writer["bus_address"]
        assert 0 <= index < writer["bytes"] <= 2
        value = writer["value"] >> (8 * (writer["bytes"] - 1 - index)) & 255
        assert value == (row["opcode"] >> (8 * (1 - lane)) & 255)


def trial(a, root, mode, steps):
    root.mkdir()
    driver = None
    if mode == "stock":
        fw, cue = a.bios, a.cue
        driver = stock.disc_driver(cue)
        assert stock.file_digest(fw) == stock.BIOS_SHA
    else:
        fw, cue = fixture(root, mode)
    env = host_environment(
        a.binary,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw.parent),
        EMUCAP_SATURN_JP_BIOS=str(fw),
    )
    w = Witness(root, env, a.bin / "emucap-mcp")
    h = None
    try:
        w.process.initialize()
        plan = w.call("launch_plan", dict(system="saturn", content_path=str(cue)))
        members = plan["next_action"]["then_call"]["arguments"][
            "indirect_media_approval"
        ]["members"]
        h = w.launch_frozen("saturn", cue, media_members=members)
        verify_launch(h, a.binary)
        w.speed(dict(mode="unlimited"))
        status = w.call("status")
        for n in steps:
            warmup(w, status, n)
        s = probe.snapshot(w)
        rows = s["rows"]
        assert rows
        for r in rows:
            check(r)
        guest_words = None
        if mode in SCSP_DMA:
            guest_words = w.call("read_memory", dict(memory_type="workramh", address=0x1060, length=4))["hex"]
            check_scsp(rows, mode, guest_words)
        elif driver:
            for r in rows:
                assert r["opcode"] == int.from_bytes(
                    driver[r["pc"] : r["pc"] + 2], "big"
                )
                assert all(r["ram_byte_writers"])
        elif mode in ("local-rmw", "local-alias"):
            pcs = ([0x100, 0x108, 0x110, 0x116, 0xFF000120, 0xFF000122] if mode == "local-alias"
                   else [0x100, 0x106, 0x10C, 0x110, 0x120, 0x122])
            assert [r["pc"] for r in rows] == pcs, rows
            fetched = rows[4]
            assert fetched["opcode"] == 0x7081 and rows[5]["d"][0] == 0xFFFFFF81
            for writer, instruction, width in zip(fetched["ram_byte_writers"], rows[1:3], (2, 1)):
                assert writer["source"] == 6 and writer["bytes"] == width
                assert writer["instruction"] == {k: instruction[k] for k in ("ordinal", "pc", "opcode")}
            assert fetched["ram_byte_writers"][0]["order"] < fetched["ram_byte_writers"][1]["order"]
        elif mode == "local-restore":
            assert len(rows) == 256
            for row in rows:
                assert row["pc"] == 0x120 and row["opcode"] == 0x60FE
                for writer in row["ram_byte_writers"]:
                    assert writer["source"] == 6 and writer["instruction"] == {
                        "ordinal": 0, "pc": 0x100, "opcode": 0x31FC,
                    }
        elif mode == "exception":
            assert [r["pc"] for r in rows] == [0x7000, 0x13E, 0x140], rows
            assert rows[1]["opcode"] == 0x7002 and rows[2]["d"][0] == 2
            for writer in rows[1]["ram_byte_writers"]:
                assert writer["source"] == 6 and writer["instruction"] is None
                assert writer["sound_address"] == 0x13E and writer["bytes"] == 2
        else:
            assert [(r["pc"], r["opcode"]) for r in rows] == [
                (0x100, 0x11FC),
                (0x106, 0x4E71),
                (0x108, 0x7007),
                (0x10A, 0x4E72),
            ], rows
            expected = [2 if mode == "slave" else 1] * 16
            for level, start, length in DMA_COPIES.get(mode, ()):
                expected[start : start + length] = [3 + level] * length
            for r in rows:
                for lane, writer in enumerate(r["ram_byte_writers"]):
                    if r["pc"] == 0x108 and lane == 1:
                        assert writer["source"] == 6 and writer["value"] == 7
                        assert writer["sound_address"] == 0x109 and writer["bytes"] == 1
                        assert writer["instruction"] == {"pc": 0x100, "ordinal": 0, "opcode": 0x11FC}
                    else:
                        assert writer and writer["source"] == expected[r["pc"] - 0x100 + lane], r
        after_load = None
        if driver or mode == "local-restore":
            state = root / "sound.mcs"
            w.call("save_state", dict(path=str(state)))
            w.call("load_state", dict(path=str(state)))
            assert probe.snapshot(w)["epoch"] != s["epoch"]
            warmup(w, status, 1)
            restored = probe.snapshot(w)
            assert len(restored["rows"]) == 256
            if mode == "local-restore":
                assert all(r["pc"] == 0x120 and r["opcode"] == 0x60FE for r in restored["rows"])
            assert all(r["ram_byte_writers"] == [None, None] for r in restored["rows"])
            after_load = dict(
                dispatch=restored["next"], unattributed=len(restored["rows"])
            )
        digest = hashlib.sha256(
            json.dumps(rows, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest()
        return dict(
            mode=mode,
            restored=after_load,
            guest_words=guest_words,
            rows_sha256=digest,
            host=h["host_build"],
            total=s["next"],
            retained=len(rows),
            pcs=len(set(r["pc"] for r in rows)),
            byte_sources=dict(
                Counter(
                    str(wr["source"]) if wr else "unknown"
                    for r in rows
                    for wr in r["ram_byte_writers"]
                )
            ),
            focused_rows=rows if len(rows) < 256 else None,
            first=rows[0],
            last=rows[-1],
        )
    finally:
        if h:
            w.call("stop", dict(launch_id=h["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ["repo", "bin", "binary", "output", "cue", "bios"]:
        parser.add_argument(
            "--" + name, type=Path, required=name in ["repo", "bin", "output"]
        )
    parser.add_argument(
        "--mode", choices=["master", "slave", *DMA_COPIES, *SCSP_DMA, "local-rmw", "local-alias", "local-restore", "exception", "stock"], required=True
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        if args.mode == "stock":
            result = trial(args, Path(tmp) / "whole", args.mode, [850])
            split = trial(args, Path(tmp) / "split", args.mode, [670, 180])
            assert result == split
        else:
            result = trial(args, Path(tmp) / "run", args.mode, [4])
    args.output.write_text(json.dumps(result, indent=2) + "\n")
