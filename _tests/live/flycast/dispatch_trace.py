#!/usr/bin/env python3
"""Check actual SH4 opcodes, both delay-slot paths, mode bits and frozen trace retention."""

import argparse
import json
import os
from pathlib import Path
import struct

from instruction_clock import ENTRY, ROOT, Witness, free_port, write_elf


# SETT; STC SR,R1; LDC R1,SSR; CLRT; load target into SPC; RTE; STC SR,R3.
# The RTE slot fetches with T clear and executes with T set. The ordinary
# branch slot updates R4. Changing that instruction tests retained fetch bytes.
WORDS = (0x0018, 0x0102, 0x413E, 0x0008, 0xD204, 0x424E, 0x002B, 0x0302,
         0xD503, 0x456A, 0xAFF4, 0x7401, 0x0009, 0x0009)
FPSCR = 0x00340001


def campaign(w, out):
    revision = w.call("debug", {"operation": "describe"})["capability_revision"]

    def debug(op, **args):
        return w.call("debug", dict(operation=op, known_capability_revision=revision, arguments=args))

    def breakpoint():
        return w.call("set_breakpoint", dict(kind="exec", start=ENTRY, end=ENTRY,
                                            memory_type="cpu", pause_on_hit=True))

    def advance():
        result = w.call("step", dict(unit="frames", count=2))
        assert result["status"] == "interrupted", result
        hit, = w.call("poll_events")["events"]
        assert hit["pc"] == ENTRY, hit
        return hit

    first = breakpoint()
    advance()
    debug("set_trace", enabled=True)
    park = w.call("get_state")
    start = park["processor_observation"]["clock"]
    end = advance()
    trace = debug("get_trace", count=32)
    rows = trace["trace"]
    assert len(rows) == 12 and trace["overwritten"] == 0, trace
    assert [r["pc"] for r in rows] == list(range(ENTRY, ENTRY + 24, 2))
    assert [r["opcode"] for r in rows] == list(WORDS[:12])
    assert [r["slot_kind"] for r in rows] == [0] * 7 + [2] + [0] * 3 + [1]
    assert [r["ordinal"] for r in rows] == list(range(rows[0]["ordinal"], rows[0]["ordinal"] + 12))
    assert rows[0]["ordinal"] == park["processor_observation"]["next_dispatch_ordinal"]
    assert rows[-1]["ordinal"] + 1 == end["next_dispatch_ordinal"]
    registers = rows[0]["registers"]
    for key in ("sr", "fpscr", "fpul", "mach", "macl", "ssr", "spc", "sgr", "dbr", "gbr", "vbr", "pr"):
        assert registers[key] == park["state"]["cpu." + key]
    for key in ("r", "r_bank", "fr", "xf"):
        for i, value in enumerate(registers[key]):
            assert value == park["state"][f"cpu.{key}{i}"]
    ticks = [r["clock"]["value"] for r in rows]
    assert ticks == sorted(ticks) and start["value"] <= ticks[0] <= ticks[-1] <= end["clock"]["value"]
    assert all(r["clock"]["clock_epoch"] == start["clock_epoch"] for r in rows)
    slot = rows[7]
    assert slot["fetch_sr"] & 1 == 0 and slot["registers"]["sr"] & 1
    assert rows[8]["registers"]["r"][3] == slot["registers"]["sr"]
    assert rows[10]["registers"]["fpscr"] == FPSCR
    assert end["registers"]["r4"] == (rows[11]["registers"]["r"][4] + 1) & 0xFFFFFFFF
    assert all([len(r["registers"][k]) for k in ("r", "r_bank", "fr", "xf")] == [16, 8, 16, 16] for r in rows)
    w.call("write_memory", dict(memory_type="ram", address=0x10000 + 22, hex="0274"))
    assert debug("get_trace", count=12)["trace"] == rows
    end2 = advance()
    changed = debug("get_trace", count=12)["trace"]
    assert changed[-1]["opcode"] == 0x7402
    assert end2["registers"]["r4"] == (end["registers"]["r4"] + 2) & 0xFFFFFFFF
    w.call("clear_breakpoint", {"id": first["id"]})
    stepped = w.call("step", dict(unit="frames", count=1))
    assert stepped["status"] == "completed", stepped
    tail = debug("get_trace", count=32)
    assert tail["overwritten"] > 0 and tail["ring_capacity"] == 4096, tail
    assert tail["trace"][-1]["ordinal"] - rows[0]["ordinal"] + 1 == 4096 + tail["overwritten"]
    debug("set_trace", enabled=False)
    (out / "result.json").write_text(json.dumps({"loop": rows, "mutated_delay_slot": changed[-1],
        "retained_rows": tail["ring_capacity"], "overwritten": tail["overwritten"]}, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--flycast", type=Path)
    parser.add_argument("--mcp", type=Path)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    elf = out / "delay.elf"
    write_elf(elf, struct.pack("<14H2I", *WORDS, ENTRY + 16, FPSCR))
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT))
    if args.flycast:
        env.update(FLYCAST_APP=str(args.flycast.resolve()), EMUCAP_EMU_HOME=str(out / "home"))
    w = Witness(out, env, binary=args.mcp)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system="dc", content_path=str(elf), sound=False, display=False))
        w.call("pause")
        campaign(w, out)
    finally:
        try:
            if launch:
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
