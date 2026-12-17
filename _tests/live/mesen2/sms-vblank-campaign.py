#!/usr/bin/env python3
"""Compare uninterrupted VDP VBlank/HALT campaigns on Game Gear and Master System."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

write_index = importlib.import_module("snes-poll-campaign").write_index
CPU = "sms_z80_dispatch"
FENCE = "mesen_instruction_counter_fence"
CLASSES = ["frame_boundary", CPU, FENCE, "frame_completed"]


def image(path):
    data = bytearray(32768)
    data[:3] = bytes.fromhex("c30001")
    # Read/ack VDP status, preserve its VBlank bit in RAM, increment count,
    # enable maskable interrupts and return from IM1 through the real stack.
    handler = bytes.fromhex("dbbf 3202c0 2a00c0 23 2200c0 fb ed4d")
    data[0x38 : 0x38 + len(handler)] = handler
    setup = bytes.fromhex(
        "f3 31f0df 210000 2200c0 3e04 d3bf 3e80 d3bf 3e60 d3bf 3e81 d3bf dbbf ed56 fb"
    )
    halt = 0x100 + len(setup)
    data[0x100 : halt + 3] = setup + bytes.fromhex("76 18fd")
    path.write_bytes(data)
    return halt


def capture(args, d, rom, halt, window):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(d / "home"),
    )
    env.pop("MESEN_BIN", None)
    w = Witness(d, env, args.bin / "emucap-mcp")
    cartridge = rom.read_bytes()
    refs = []
    histogram = Counter()
    pcs = Counter()
    spacing = Counter()
    ordered = hashlib.sha256()
    last_entry = None
    last_pc = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("gamegear", rom, execution_profile="repeatable")
        try:
            rev = w.call("status")["capability_revision"]
            for start in range(0, args.frames, window):
                origin = "next_frame_boundary" if start else "launch_first_instruction"
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=rev,
                        arguments=dict(
                            origin=origin,
                            frames=window,
                            output_root=str(d),
                            event_classes=CLASSES,
                        ),
                    ),
                )
                path = Path(ref["bundle_path"])
                m = json.loads((path / "manifest.json").read_bytes())
                assert ref["integrity"] == "complete" and not ref["dropped"], (
                    ref,
                    m["terminal"],
                )
                scope = m["scope"]
                assert (scope["f_start"], scope["f_end"]) == (start, start + window), (
                    scope
                )
                refs.append(
                    dict(ref, origin=origin, f_start=start, f_end=start + window)
                )
                for f in sorted((path / "events").glob("*.ndjson")):
                    with f.open("rb") as stream:
                        for line in stream:
                            e = json.loads(line)
                            if e["class"] == "frame_boundary":
                                in_frame = 0
                            if e["class"] == "frame_completed":
                                histogram[in_frame] += 1
                            if e["class"] != CPU:
                                continue
                            p = e["payload"]
                            pc = p["pc"]
                            assert p["opcode_prefix"] == cartridge[pc], p
                            tick = e["clock"]["tick"]
                            in_frame += 1
                            pcs[pc] += 1
                            if pc == 0x38:
                                assert (
                                    p["active_irqs"] == 1
                                    and p["im"] == 1
                                    and p["opcode_prefix"] == 0xDB
                                ), p
                                assert (
                                    last_pc == halt
                                    and p["sp"] == 0xDFEE
                                    and not p["iff1"]
                                ), (last_pc, p)
                                if last_entry is not None:
                                    spacing[tick - last_entry] += 1
                                last_entry = tick
                            if pc == 0x3A:
                                assert p["a"] & 0x80 and p["active_irqs"] == 0, p
                            if pc == 0x41:
                                assert (p["h"] << 8) + p["l"] == pcs[0x38] & 0xFFFF, p
                            if pc == halt + 1:
                                assert (
                                    last_pc == 0x45 and p["sp"] == 0xDFF0 and p["iff1"]
                                ), (last_pc, p)
                            if pc == 0x45:
                                assert (
                                    p["opcode_prefix"] == 0xED and p["sp"] == 0xDFEE
                                ), p
                            if pc == halt:
                                assert p["opcode_prefix"] == 0x76, p
                            last_pc = pc
                            ordered.update(
                                pc.to_bytes(2, "little") + tick.to_bytes(8, "little")
                            )
            raw = bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="smsMemory", address=0xC000, length=3),
                )["hex"]
            )
            assert (
                int.from_bytes(raw[:2], "little") == (pcs[0x38] & 0xFFFF)
                and pcs[0x38] == pcs[0x45]
                and raw[2] & 0x80
            ), (raw, pcs)
            assert abs(pcs[0x38] - args.frames) <= 1 and pcs[halt] >= pcs[0x38]
        finally:
            w.call("stop", dict(launch_id=launch["launch_id"]))
    finally:
        w.process.close()
    idx = write_index(d / "campaign.ndjson", refs)
    receipt = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "verify-instruction-campaign", idx]
        )
    )
    assert (
        receipt["start"] == {"ordinal": 0, "tick": 0}
        and receipt["runtime"]["execution_profile"]["id"] == "mesen_sms_repeatable"
    )
    assert receipt["instruction_records"] == sum(pcs.values())
    return idx, dict(
        receipt=receipt,
        frame_instruction_histogram=histogram,
        guest_ram=raw.hex(),
        halt=pcs[halt],
        reti=pcs[0x45],
        vector=pcs[0x38],
        irq_spacing_ticks=spacing,
        pc_tick_sha256=ordered.hexdigest(),
        event_bytes=sum(r["bytes"] for r in refs),
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=(120, 240))
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--systems", nargs="+", choices=("gg", "sms"), default=["gg", "sms"])
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    if (
        a.frames < 2
        or min(a.windows) < 1
        or len(set(a.windows)) != 2
        or any(a.frames % n for n in a.windows)
    ):
        p.error("choose two different divisors of the positive frame count")
    result = {}
    with tempfile.TemporaryDirectory(prefix="sms-vblank-") as temp:
        d = Path(temp)
        for mode in a.systems:
            rom = d / f"vblank.{mode}"
            halt = image(rom)
            with ThreadPoolExecutor(max_workers=2) as pool:
                futures = [
                    pool.submit(capture, a, d / f"{mode}-{w}", rom, halt, w)
                    for w in a.windows
                ]
                pairs = [f.result() for f in futures]
            a1, a2 = [item[1] for item in pairs]
            for k in (
                "frame_instruction_histogram",
                "guest_ram",
                "halt",
                "reti",
                "vector",
                "irq_spacing_ticks",
                "pc_tick_sha256",
            ):
                assert a1[k] == a2[k], k
            comparison = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "compare-instruction-campaigns",
                        pairs[0][0],
                        pairs[1][0],
                    ]
                )
            )
            result[mode] = dict(
                partitions=a.windows,
                frames=a.frames,
                runs=[a1, a2],
                comparison=comparison,
            )
            a.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
