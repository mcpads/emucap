#!/usr/bin/env python3
"""Observe a GBA VBlank IRQ in the maintained ARM7TDMI dispatch trace and native IRQ breakpoint."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess

from support import McpProcess, ROOT

BASE = 0x08000000
RAM = 0x02000000
CPU = "gba_arm7tdmi_dispatch"
CLASSES = ["frame_boundary", "mesen_instruction_counter_fence", CPU, "frame_completed"]


THUMB_ENTRY = 0x240
THUMB_RESUME = THUMB_ENTRY + 6


def thumb_halt_loop(bios, rom):
    # Thumb BL sets LR to the halfword at +6 with bit 0 set. A nearby BX r7
    # veneer calls BIOS, where the guest may write HALTCNT and execute SWI.
    struct.pack_into(
        "<3H", bios, 0x60, 0xDF00, 0x7026, 0x4770
    )  # SWI; STRB r6,[r4]; BX lr
    halfwords = (
        0x2761,  # MOVS r7,#0x61
        0xF000,
        0xF80D,  # BL veneer at +0x20
        0x886B,  # LDRH r3,[r5,#2] (IF)
        0x610B,  # STR r3,[r1,#16]
        0x694B,  # LDR r3,[r1,#20]
        0x3301,  # ADDS r3,#1
        0x614B,  # STR r3,[r1,#20]
        0x806A,  # STRH r2,[r5,#2] (acknowledge VBlank)
        0xE7F6,  # B back to the BL
    )
    struct.pack_into("<10H", rom, THUMB_ENTRY, *halfwords)
    struct.pack_into("<H", rom, THUMB_ENTRY + 0x20, 0x4738)  # BX r7


def firmware_and_rom(
    output, enabled, exception_controls=False, ldm_return=False, thumb=False
):
    # Generated BIOS: execute a direct literal jump for reset and for vector 0x18.
    # The IRQ stub in Game Pak memory acknowledges IF and returns with SUBS pc,lr,#4.
    start = 0xC0
    handler = 0x180
    rom = bytearray(32768)

    def words(image, offset, values):
        struct.pack_into("<" + "I" * len(values), image, offset, *values)

    bios = bytearray(16384)
    words(bios, 0, [0xE51FF004, BASE])
    words(bios, 0x18, [0xE51FF004, BASE + handler])
    words(
        bios, 0x40, [0xE5C46000, 0xE12FFF1E]
    )  # HALTCNT accepts writes while executing BIOS.
    if exception_controls:
        # Real SWI + supervisor MOVS PC,LR, then a normal BX LR in BIOS.
        words(bios, 0x08, [0xE1B0F00E])
        words(bios, 0x40, [0xEF000000, 0xE5C46000, 0xE12FFF1E])
    words(rom, 0, [0xEA00002E])
    # r0=IO, r1=EWRAM, r5=IE/IF, r4=HALTCNT, r2=1 for the IRQ source.
    main = [
        0xE321F05F,
        0xE3A00301,
        0xE3A01402,
        0xE2805C02,
        0xE2804C03,
        0xE2844001,
        0xE3A02001,
        0xE3A03008,
        0xE1C030B4,
        0xE1C520B0,
        0xE3A03000 | int(enabled),
        0xE5C53008,
        0xE3A06000,
    ]
    if thumb:
        # Enter Thumb at a known halfword; the vector and IRQ stub still execute ARM.
        main += [0xE59F7000, 0xE12FFF17, BASE + THUMB_ENTRY + 1]
        thumb_halt_loop(bios, rom)
    else:
        loop = BASE + start + 4 * len(main)
        # HALT wakes on IE & IF, including the IME=0 control. Preserve architectural flags.
        main += [
            0xE1A0E00F,
            0xE3A0F040,
            0xE1D530B2,
            0xE5813010,
            0xE5913014,
            0xE2833001,
            0xE5813014,
        ]
        main += [0xE1C520B2]  # both guests acknowledge any still-pending IF after HALT.
        addr = BASE + start + 4 * len(main)
        main += [0xEA000000 | (((loop - addr - 8) // 4) & 0xFFFFFF)]
    words(rom, start, main)
    irq = [
        0xE5918000,
        0xE2888001,
        0xE5818000,  # increment guest acceptance count
        0xE14F9000,
        0xE5819004,
        0xE581E008,  # SPSR_irq and architectural LR_irq
        0xE1D5A0B2,
        0xE581A00C,
        0xE1C520B2,  # observe actual IF bits; acknowledge VBlank
        0xE25EF004,
    ]  # SUBS pc,lr,#4
    if exception_controls:
        # Both BX and a plain PC write execute in IRQ mode. Only the last SUBS returns from IRQ.
        irq[-1:-1] = [0xE28FB000, 0xE12FFF1B, 0xE1A0F00F, 0xE1A00000]
    if ldm_return:
        # Trace the ARM7 LDM exception return using a guest-written target at EWRAM+24.
        irq[-1:] = [0xE281C018, 0xE24EB004, 0xE58CB000, 0xE8DC8000]
    words(rom, handler, irq)
    outbios = output / "fixture-bios.bin"
    outrom = output / "vblank.gba"
    outbios.write_bytes(bios)
    outrom.write_bytes(rom)
    return outbios, outrom, BASE + handler + 4 * (len(irq) - 1)


def session(a, enabled):
    out = a.output / ("enabled-ldm" if a.ldm else "enabled" if enabled else "masked")
    out.mkdir()
    bios, rom, ret = firmware_and_rom(out, enabled, a.transitions, a.ldm, a.thumb)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(port),
        EMUCAP_GBA_BIOS=str(bios),
    )
    if a.native:
        env["MESEN_BIN"] = str(a.native.resolve())
    else:
        env.pop("MESEN_BIN", None)
    mcp = McpProcess(a.bin / "emucap-mcp", env, out / "mcp.log")

    def call(name, **kw):
        result = mcp.tool(name, kw)
        with (out / "calls.jsonl").open("a") as f:
            print(json.dumps({"tool": name, "result": result}), file=f)
        return result

    launch = None
    try:
        mcp.initialize()
        launch = call(
            "launch",
            system="gba",
            content_path=str(rom),
            start_frozen=True,
            sound=False,
            display=False,
        )
        status = call("status")

        def history(**params):
            return call(
                "debug",
                operation="read_irq_transitions",
                known_capability_revision=status["capability_revision"],
                arguments=params,
            )

        def expired(cursor):
            try:
                history(cursor=cursor)
            except RuntimeError as error:
                assert "cursor" in str(error).lower(), error
            else:
                raise AssertionError("expired IRQ cursor accepted")

        def capture():
            window = call(
                "debug",
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    origin="launch_first_instruction",
                    frames=2,
                    event_classes=CLASSES,
                    output_root=str(out),
                ),
            )
            assert window["integrity"] == "complete" and window["dropped"] == 0, window
            directory = Path(window["bundle_path"])
            proof = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        directory,
                        "--manifest-sha256",
                        window["manifest_sha256"],
                    ]
                )
            )
            rows = [
                json.loads(line)
                for f in sorted((directory / "events").glob("*.ndjson"))
                for line in f.read_text().splitlines()
            ]
            rows = [
                (r["clock"]["tick"], r["payload"]) for r in rows if r["class"] == CPU
            ]
            assert proof["instruction_records"] == len(rows) and rows
            vectors = [i for i, (_, r) in enumerate(rows) if r["pc"] == 0x18]
            returns = [i for i, (_, r) in enumerate(rows) if r["pc"] == ret]
            assert len(vectors) == len(returns) == int(enabled), (
                vectors,
                returns,
                [hex(r["pc"]) for _, r in rows][:100],
            )
            locations = []
            if enabled:
                i, j = vectors[0], returns[0]
                v = rows[i][1]
                end = rows[j][1]
                resumed = rows[j + 1][1]
                assert (
                    i < j
                    and v["opcode"] == 0xE51FF004
                    and v["width"] == 4
                    and v["r15"] == 0x20
                )
                assert (
                    v["cpsr"] & 0xBF == 0x92
                    and v["spsr"] == v["spsr_irq"]
                    and v["spsr"] & 0xBF == (0x3F if a.thumb else 0x1F)
                )
                assert v["r14"] == v["r14_irq"] and rows[i + 1][1]["pc"] == BASE + 0x180
                assert (
                    end["opcode"] == (0xE8DC8000 if a.ldm else 0xE25EF004)
                    and resumed["pc"] == end["r14_irq"] - 4
                )
                assert (
                    resumed["cpsr"] == end["spsr_irq"] == v["spsr_irq"]
                    and resumed["r14"] == resumed["r14_usr"]
                )
                if a.thumb:
                    assert resumed["width"] == 2 and resumed["opcode"] == 0x886B
                    assert resumed["pc"] == BASE + THUMB_RESUME
                    assert resumed["r15"] == resumed["pc"] + 4
                locations = [
                    {
                        "pc": r["pc"],
                        "ordinal": r["ordinal"],
                        "tick": t,
                        "cpsr": r["cpsr"],
                        "spsr_irq": r["spsr_irq"],
                        "lr_irq": r["r14_irq"],
                    }
                    for t, r in [rows[i], rows[j], rows[j + 1]]
                ]
            if a.transitions:
                page = history()
                rows_irq = page["entries"]
                assert page["evicted_count"] == 0 and page["end_sequence"] == 2 * int(
                    enabled
                )
                if enabled:
                    accepted, returned = rows_irq
                    assert [r["kind"] for r in rows_irq] == [
                        "irq_accepted",
                        "irq_return",
                    ]
                    assert all(r["exception"] == "hardware_irq" for r in rows_irq)
                    assert (
                        accepted["next_cpu_ordinal"],
                        accepted["destination_pc"],
                        accepted["completion_tick"],
                        accepted["cpsr_after"],
                        accepted["spsr_irq"],
                        accepted["lr_irq"],
                    ) == (
                        v["ordinal"],
                        v["pc"],
                        rows[i][0],
                        v["cpsr"],
                        v["spsr_irq"],
                        v["r14_irq"],
                    )
                    assert (
                        accepted["pc"] == rows[i - 1][1]["pc"]
                        and accepted["opcode"] == rows[i - 1][1]["opcode"]
                    )
                    assert accepted["clock"]["tick"] <= accepted["completion_tick"]
                    assert accepted["cpsr_before"] == v["spsr_irq"]
                    assert (
                        returned["cpu_ordinal"],
                        returned["pc"],
                        returned["opcode"],
                        returned["clock"]["tick"],
                        returned["completion_tick"],
                        returned["cpsr_before"],
                        returned["destination_pc"],
                        returned["cpsr_after"],
                        returned["lr_irq"],
                    ) == (
                        end["ordinal"],
                        ret,
                        end["opcode"],
                        rows[j][0],
                        rows[j + 1][0],
                        end["cpsr"],
                        resumed["pc"],
                        resumed["cpsr"],
                        end["r14_irq"],
                    )
                    first_page = history(limit=1)
                    assert history(cursor=first_page["next_cursor"])["entries"] == [
                        returned
                    ]
                    assert accepted["interrupted_pc"] == resumed["pc"]
                    if a.thumb:
                        owner = rows[i - 1][1]
                        assert (owner["pc"], owner["opcode"], owner["width"]) == (
                            0x64,
                            0x4770,
                            2,
                        )
                        assert (
                            owner["cpsr"] & 0x20
                            and accepted["lr_irq"] == BASE + THUMB_RESUME + 4
                        )
                    for opcode in (
                        0xDF00 if a.thumb else 0xEF000000,
                        0xE1B0F00E,
                        0xE12FFF1B,
                        0xE1A0F00F,
                    ):
                        assert any(r["opcode"] == opcode for _, r in rows)
                else:
                    assert not rows_irq
            ram = struct.unpack(
                "<6I",
                bytes.fromhex(
                    call(
                        "read_memory", memory_type="gbaMemory", address=RAM, length=24
                    )["hex"]
                ),
            )
            assert ram[5] > 0 and (
                (
                    ram[0] > 0
                    and ram[3] & 1
                    and ram[1] == v["spsr_irq"]
                    and ram[2] == v["r14_irq"]
                )
                if enabled
                else ram[0] == 0 and ram[4] & 1
            ), ram
            semantic = [
                (t, {k: v for k, v in p.items() if k not in ("epoch", "ordinal")})
                for t, p in rows
            ]
            return {
                **({"irq_transitions": rows_irq} if a.transitions else {}),
                "instructions": len(rows),
                "vectors": len(vectors),
                "returns": len(returns),
                "locations": locations,
                "guest_ram": ram,
                "digest": hashlib.sha256(
                    json.dumps(semantic, sort_keys=True).encode()
                ).hexdigest(),
                "manifest_sha256": window["manifest_sha256"],
                "bundle": str(directory),
            }

        first = capture()

        def park():
            # First Game Pak instruction following the HALT routine.
            pc = BASE + (THUMB_RESUME if a.thumb else 0xC0 + 4 * (13 + 2))
            call(
                "set_breakpoint",
                kind="exec",
                memory_type="gbaMemory",
                start=pc,
                end=pc,
                pause_on_hit=True,
            )
            call("step", unit="frames", count=3)
            hits = call("poll_events")["events"]
            assert any(e.get("address") == pc or e.get("pc") == pc for e in hits), hits
            call("clear_all_breakpoints")
            call("step", unit="instructions", count=1)
            assert call("status")["halt_savestate_safe"]

        # Public instruction-halt savestate and native IRQ callback are a separate observation.
        # Save after setup, restore twice and compare the same three-frame span.
        park()
        save = out / "before.mss"
        call("save_state", path=str(save))

        def repeat():
            if a.transitions:
                prior = history()["next_cursor"]
            call("load_state", path=str(save))
            if a.transitions:
                expired(prior)
                assert history()["end_sequence"] == 0
            call(
                "set_breakpoint",
                kind="irq",
                memory_type="gbaMemory",
                start=0,
                end=0,
                pause_on_hit=False,
            )
            call("step", unit="frames", count=3)
            batch = call("poll_events")
            live = [e for e in batch["events"] if e["kind"] == "irq"]
            assert [e["pc"] for e in live] == (
                [0x20] * 3 if enabled else []
            ) and not batch["dropped"], batch
            memory = call(
                "read_memory", memory_type="gbaMemory", address=RAM, length=24
            )["hex"]
            restored_irq = []
            if a.transitions:
                page = history()
                restored_irq = page["entries"]
                assert [e["kind"] for e in restored_irq] == (
                    ["irq_accepted", "irq_return"] * 3 if enabled else []
                )
                assert page["evicted_count"] == 0
            call("clear_all_breakpoints")
            park()
            return dict(pcs=[e["pc"] for e in live], ram=memory, irq=restored_irq)

        repeated = repeat()
        assert repeat() == repeated
        overflow = None
        if a.transitions and enabled:
            before = history()["next_cursor"]
            call("step", unit="frames", count=40)
            after = history()
            assert (
                after["first_retained"]
                == after["end_sequence"] - 64
                > before["next_sequence"]
            )
            assert after["evicted_count"] == after["first_retained"]
            expired(before)
            page2 = history(cursor=after["next_cursor"])
            assert [r["sequence"] for r in after["entries"] + page2["entries"]] == list(
                range(after["first_retained"], after["end_sequence"])
            )
            overflow = {
                k: after[k] for k in ("first_retained", "end_sequence", "evicted_count")
            }
        return {
            "overflow": overflow,
            "launch": launch["host_build"],
            "rom": hashlib.sha256(rom.read_bytes()).hexdigest(),
            "bios": hashlib.sha256(bios.read_bytes()).hexdigest(),
            "save": hashlib.sha256(save.read_bytes()).hexdigest(),
            "recorded": first,
            "restored": repeated,
        }
    finally:
        try:
            if launch:
                call("stop", launch_id=launch["launch_id"])
        finally:
            mcp.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument(
        "--native", type=Path, help="explicit candidate with its matching worktree lock"
    )
    parser.add_argument(
        "--transitions",
        action="store_true",
        help="qualify 0052 native history against dispatch and guest RAM",
    )
    parser.add_argument(
        "--thumb",
        action="store_true",
        help="interrupt a Thumb BIOS-to-Game-Pak return and verify the resumed halfword",
    )
    a = parser.parse_args()
    if a.thumb and not a.transitions:
        parser.error("--thumb requires --transitions")
    a.output = a.output.resolve()
    a.output.mkdir(parents=True)
    a.ldm = False
    result = {key: session(a, key == "enabled") for key in ("enabled", "masked")}
    if a.transitions:
        a.ldm = True
        result["enabled-ldm"] = session(a, True)
    on = (a.output / "enabled/vblank.gba").read_bytes()
    off = (a.output / "masked/vblank.gba").read_bytes()
    assert sum(a != b for a, b in zip(on, off, strict=True)) == 1
    (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
