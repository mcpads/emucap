#!/usr/bin/env python3
"""Compare cold, uninterrupted timer-IRQ and HALT instruction campaigns on DMG/CGB."""
import argparse
import collections
from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import sys
import subprocess
import tempfile

from support import ROOT, default_binary
from gb_halt_irq import observe

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port

write_index = importlib.import_module("snes-poll-campaign").write_index
CPU = "gb_sm83_dispatch"
FENCE = "mesen_instruction_counter_fence"
CLASSES = ["frame_boundary", FENCE, CPU, "frame_completed"]


def image(path, system):
    data = bytearray(32768)
    data[0x100:0x103] = bytes.fromhex("c35001")
    data[0x143] = 0x80 if system == "gbc" else 0
    data[0x134:0x13F] = b"EMUCAP HALT"

    def put(address, code):
        code = bytes.fromhex(code)
        data[address : address + len(code)] = code

    # Guest increments a 16-bit counter once per real TIMA service.
    put(0x50, "03 79 ea00c0 78 ea01c0 d9")
    # 4096 Hz timer, overflow every 262144 clocks (3 or 4 LCD frames).
    code = bytes.fromhex(
        "f3 31f0df 010000 af ea00c0 ea01c0 e00f e004 e005 e006 3e91 e040 3e04 eaffff e007 fb 00"
    )
    halt = 0x150 + len(code)
    data[0x150:halt] = code
    put(halt, "76 18fd")
    data[0x14D] = (-sum(data[0x134:0x14D]) - 25) & 255
    data[0x14E:0x150] = (sum(data) & 65535).to_bytes(2, "big")
    path.write_bytes(data)
    return halt


def boot():
    # Source a private copy of the installed app; preserve the assembly/core and
    # its sidecar and keep generated firmware out of the canonical Mesen home.
    binary = default_binary() if (default_binary().is_file()) else None
    if not binary:
        raise RuntimeError(
            "run from a repository with an installed Mesen host or pass --binary"
        )
    return binary


def host(top, binary):
    binary = binary.resolve()
    target = top / "host"
    app = next((p for p in binary.parents if p.suffix == ".app"), None)
    if app:
        dst = target / app.name
        shutil.copytree(app, dst, symlinks=True)
        exe = dst / binary.relative_to(app)
    else:
        shutil.copytree(binary.parent, target)
        exe = target / binary.name
    firmware = exe.parent / "Firmware"
    firmware.mkdir(exist_ok=True)
    bootroms = {}
    for model, name, size in [
        ("gb", "dmg_boot.bin", 256),
        ("gbc", "cgb_boot.bin", 2304),
    ]:
        raw = bytearray(size)
        raw[:5] = bytes.fromhex("3e01 c3fe00")  # LD A,1; JP $00fe
        raw[0xFE:0x100] = bytes.fromhex("e050")  # Unmap boot ROM on next fetch ($0100)
        (firmware / name).write_bytes(raw)
        bootroms[model] = bytes(raw)
    return exe, bootroms


def campaign(args, d, model, rom, halt, raw, exe, window):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(d / "home"),
        MESEN_BIN=str(exe),
    )
    w = Witness(d, env, args.bin / "emucap-mcp")
    refs = []
    hist = collections.Counter()
    pcs = collections.Counter()
    tick_first = None
    tick_last = None
    accept_ticks = []
    curr_frame = None
    last_tick = -1
    count = 0
    activity = hashlib.sha256()
    try:
        w.process.initialize()
        session = w.launch_frozen(model, rom)
        try:
            status = w.call("status")

            def peek(address, length):
                return bytes.fromhex(
                    w.call(
                        "read_memory",
                        dict(
                            memory_type="gameboyMemory", address=address, length=length
                        ),
                    )["hex"]
                )

            assert peek(0, 256) == raw[:256]
            if model == "gbc":
                # The cartridge occupies $100..$1ff, even with the boot ROM mapped.
                assert peek(512, len(raw) - 512) == raw[512:]
            fw = list(
                (d / "home").rglob("cgb_boot.bin" if model == "gbc" else "dmg_boot.bin")
            )
            assert len(fw) == 1 and fw[0].read_bytes() == raw, fw
            for start in range(0, args.frames, window):
                origin = (
                    "launch_first_instruction" if not start else "next_frame_boundary"
                )
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=dict(
                            origin=origin,
                            frames=window,
                            event_classes=CLASSES,
                            output_root=str(d),
                        ),
                    ),
                )
                assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
                out = Path(ref["bundle_path"])
                m = json.loads((out / "manifest.json").read_bytes())
                runtime = m["runtime"]
                assert runtime["firmware_manifest_sha256"] == hashlib.sha256(raw).hexdigest()
                scope = m["scope"]
                assert (scope["f_start"], scope["f_end"]) == (start, start + window)
                refs.append(
                    dict(ref, origin=origin, f_start=start, f_end=start + window)
                )
                window_base = count
                for f in sorted((out / "events").glob("*.ndjson")):
                    for line in f.read_bytes().splitlines():
                        e = json.loads(line)
                        p = e["payload"]
                        if e["class"] == "frame_boundary":
                            curr_frame = e["frame"]
                            in_frame = 0
                        elif e["class"] == CPU:
                            assert (
                                e["frame"] == curr_frame
                                and p["ordinal"] == count - window_base
                                and e["clock"]["tick"] >= last_tick
                            ), (count, e)
                            last_tick = e["clock"]["tick"]
                            in_frame += 1
                            count += 1
                            pc = p["pc"]
                            pcs[pc] += 1
                            if count == 1:
                                assert pc == 0 and p["opcode_prefix"] == 0x3E, p
                            if pc == 0x50:
                                accept_ticks.append(last_tick)
                            if pc == 0x59:
                                assert p["opcode_prefix"] == 0xD9, p
                        elif e["class"] == FENCE:
                            if tick_first is None:
                                tick_first = e["clock"]["tick"]
                            tick_last = e["clock"]["tick"]
                        elif e["class"] == "frame_completed":
                            assert e["frame"] == curr_frame
                            hist[in_frame] += 1
                            activity.update(in_frame.to_bytes(8, "little"))
            ram = bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="gameboyMemory", address=0xC000, length=2),
                )["hex"]
            )
            assert int.from_bytes(ram, "little") == pcs[0x50] == pcs[0x59], (ram, pcs)
            assert pcs[halt] >= pcs[0x50] > 0 and hist[0] > 0
        finally:
            w.call("stop", dict(launch_id=session["launch_id"]))
    finally:
        w.process.close()
    index = write_index(d / "campaign.jsonl", refs)
    r = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "verify-instruction-campaign", index]
        )
    )
    assert (
        r["instruction_records"] == count
        and r["windows"] == len(refs)
        and sum(hist.values()) == args.frames
    )
    return index, dict(
        receipt=r,
        per_frame_fetch_count_sha256=activity.hexdigest(),
        clock=[tick_first, tick_last],
        frame_instruction_histogram=hist,
        timer_irqs=pcs[0x50],
        timer_spacing=sorted(
            set(y - x for x, y in zip(accept_ticks, accept_ticks[1:]))
        ),
        halt_dispatches=pcs[halt],
        guest_counter=int.from_bytes(ram, "little"),
        boot_sha256=hashlib.sha256(raw).hexdigest(),
        runtime=runtime,
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", nargs=2, type=int, default=[120, 240])
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    if (
        min(a.windows) <= 0
        or a.frames <= 0
        or len(set(a.windows)) != 2
        or any(a.frames % n for n in a.windows)
    ):
        p.error("choose two distinct divisors of the frame count")
    with tempfile.TemporaryDirectory(prefix="gb-halt-campaign-") as tmp:
        t = Path(tmp)
        exe, bios = host(t, a.binary or boot())
        results = {}
        for model in ("gb", "gbc"):
            rom = t / ("timer." + model)
            halt = image(rom, model)
            with ThreadPoolExecutor(max_workers=3) as pool:
                jobs = [
                    pool.submit(
                        campaign,
                        a,
                        t / (model + str(n)),
                        model,
                        rom,
                        halt,
                        bios[model],
                        exe,
                        n,
                    )
                    for n in a.windows
                ]
                irq_job = pool.submit(
                    observe,
                    a,
                    t / (model + "-irq"),
                    model,
                    rom,
                    exe,
                    max(a.windows),
                    Witness,
                    free_port,
                )
                pairs = [j.result() for j in jobs]
                irq = irq_job.result()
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
            x, y = [i[1] for i in pairs]
            for k in [
                "clock",
                "frame_instruction_histogram",
                "timer_irqs",
                "timer_spacing",
                "halt_dispatches",
                "guest_counter",
            ]:
                assert x[k] == y[k], (model, k)
            assert (
                irq["per_frame_fetch_count_sha256"]
                == x["per_frame_fetch_count_sha256"]
                == y["per_frame_fetch_count_sha256"]
            )
            assert irq["timer_requests"] == x["guest_counter"]
            assert (
                irq["phase_counts"][0] == x["halt_dispatches"]
                and irq["phase_counts"][1] == x["guest_counter"]
            )
            assert x["clock"] == [irq["first"]["tick"], irq["last"]["tick"]]
            assert (
                irq["first"]["fetches"] == 0
                and irq["last"]["fetches"] == x["receipt"]["instruction_records"]
            )
            assert not x["timer_spacing"] or x["timer_spacing"] == [262144]
            for key in [
                "content",
                "firmware_manifest_sha256",
                "runtime_components_sha256",
                "server_build",
                "adapter_build",
                "emulator_patchset_sha256",
            ]:
                assert irq["runtime"][key] == x["runtime"][key] == y["runtime"][key]
            results[model] = dict(
                native_irq=irq,
                partitions=a.windows,
                frames=a.frames,
                campaigns=[x, y],
                comparison=comparison,
            )
            a.output.write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
