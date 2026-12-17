#!/usr/bin/env python3
"""Compare long independent SH-4 Holly/Maple IRQ campaigns at native VBlank fences."""

import argparse
import hashlib
import json
import os
import shutil
import struct
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from instruction_clock import ENTRY, ROOT, Witness, free_port, write_elf
from maple_response import COPY, RESPONSE, vblank_guest
from maple_recording import record, EVENT
from elf_entry_checks import proof as check_entry

OP = "dreamcast_sh4_instruction"
COUNTER = 0x184
MARKER = 0xDCED0036


def cartridge(path):
    data = vblank_guest()
    data.extend(bytes(0x600))
    data[0x800:0x900] = data[:0x100]
    data[0xC00:0xD00] = data[0x600:0x700]
    struct.pack_into("<5H", data, 0, 0xD102, 0xD203, 0x2122, 0xA3FB, 0x0009)
    struct.pack_into("<II", data, 12, ENTRY + 0x180, MARKER)
    struct.pack_into("<6H", data, 0x600, 0xD103, 0x6012, 0x7001, 0x2102, 0xA2FA, 0x0009)
    struct.pack_into("<I", data, 0x610, ENTRY + COUNTER)
    write_elf(path, data)


def checked(cli, *options):
    return json.loads(subprocess.check_output([cli, *options]))


def one(args, media, partition):
    out = args.output / str(partition)
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_PORT=str(free_port()),
    )
    for name in (
        "FLYCAST_APP",
        "EMUCAP_FLYCAST_BUILD_HOME",
        "EMUCAP_FLYCAST_CONFIG",
        "EMUCAP_EMU_HOME",
    ):
        env.pop(name, None)
    if args.native:
        env["FLYCAST_APP"] = str(args.native.resolve())
    w = Witness(out, env, args.bin / "emucap-mcp")
    handle = None
    refs = []
    total = 0
    try:
        w.process.initialize()
        handle = w.call(
            "launch",
            dict(
                system="dc",
                content_path=str(media),
                execution_profile="instruction_recording",
                start_frozen=args.start == 0,
                display=False,
                sound=False,
            ),
        )
        if args.start:
            w.call("pause")
        st = w.call("status")
        assert "next_frame_boundary" in st["recording_capability"]["origins"]

        def debug(op, params, fail=False):
            return w.call(
                "debug",
                dict(
                    operation=op,
                    arguments=params,
                    known_capability_revision=st["capability_revision"],
                ),
                error=fail,
            )

        def ram(offset, n):
            return bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="ram", address=0x10000 + offset, length=n),
                )["hex"]
            )

        initial_park = st["frame"]
        assert initial_park <= args.start
        for advanced in range(initial_park, args.start, 10):
            assert (
                w.call(
                    "step", dict(unit="frames", count=min(10, args.start - advanced))
                )["status"]
                == "completed"
            )
        assert int.from_bytes(ram(0x180, 4), "little") == (MARKER if args.start else 0)
        counter = int.from_bytes(ram(COUNTER, 4), "little")
        entry = None
        irq_count = 0
        timing = None
        sleep_count = 0
        for offset in range(0, args.frames, partition):
            n = min(partition, args.frames - offset)
            if args.start == 0 and offset == 0:
                entry_request = dict(
                    origin="launch_first_instruction",
                    frames=n,
                    output_root=str(bundles),
                    limits={"max_host_ms": 120000},
                    event_classes=[
                        "frame_boundary",
                        OP,
                        "dreamcast_sh4_elf_launch_fence",
                        EVENT,
                        "dreamcast_maple_fence",
                        "frame_completed",
                    ],
                )
                ref = debug("record_window", entry_request)
            else:
                ref = record(debug, bundles, n)
            assert (
                ref["integrity"] == "complete"
                and ref["dropped"] == 0
                and ref["frames"] == n
            ), ref
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            if args.start == offset == 0:
                entry = check_entry(args.bin / "emucap", ref, media)
                refused = debug("record_window", entry_request, True)
                assert "untouched HLE ELF entry" in json.dumps(refused), refused
                assert w.call("status")["frame"] == n
                entry["late_origin_refused"] = True
            per = {}
            for p in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
                with p.open() as lines:
                    for e in map(json.loads, lines):
                        event = e["class"]
                        at = e["frame"]
                        item = per.setdefault(
                            at,
                            dict(rows=0, irq=[], rte=[], slot=[], sleep=[], maple=[]),
                        )
                        payload = e["payload"]
                        tick = e["clock"]["tick"]
                        if event == OP:
                            item["rows"] += 1
                            pc = payload["pc"]
                            op = payload["opcode"]
                            if at == 0 and item["rows"] == 1:
                                assert (
                                    pc,
                                    op,
                                    payload["ordinal"],
                                    payload["slot_kind"],
                                ) == (ENTRY, 0xD102, 0, 0)
                            if pc == ENTRY + 0x600:
                                item["irq"].append(
                                    (tick, payload["spc"], payload["ssr"])
                                )
                            if op == 0x002B:
                                item["rte"].append((tick, pc, payload["spc"]))
                            if payload["slot_kind"] == 2:
                                item["slot"].append((tick, pc, payload["sr"]))
                            if op == 0x001B:
                                item["sleep"].append((tick, pc))
                        if event == EVENT:
                            item["maple"].append(payload)
            assert set(per) == set(
                range(args.start + offset, args.start + offset + n)
            ), per
            for at, item in sorted(per.items()):
                assert all(
                    len(item[k]) == 1 for k in ("irq", "rte", "slot", "maple")
                ), (at, item)
                irq_count += 1
                it, spc, ssr = item["irq"][0]
                rt, rpc, ret = item["rte"][0]
                dt, dpc, sr = item["slot"][0]
                assert item["sleep"] and all(
                    sp + 2 == spc for _, sp in item["sleep"]
                ), (at, item)
                sl, sp = item["sleep"][-1]
                sleep_count += len(item["sleep"])
                assert (
                    spc == ret and rpc + 2 == dpc and sr == ssr and it <= rt <= dt <= sl
                ), (at, item)
                assert sp + 2 == spc, (at, item)
                if timing is not None:
                    assert it > timing
                timing = sl
                total += item["rows"]
        ending = int.from_bytes(ram(COUNTER, 4), "little")
        assert int.from_bytes(ram(0x180, 4), "little") == MARKER
        assert ending - counter == irq_count == args.frames, (ending, irq_count)
        response = ram(RESPONSE, 16)
        assert response == ram(COPY, 16) and response[:4] == bytes.fromhex(
            "08002303"
        ), response.hex()
        index = out / "campaign.jsonl"
        header = dict(
            origin="next_frame_boundary" if args.start else "launch_first_instruction",
            f_start=args.start,
            f_end=args.start + args.frames,
        )
        index.write_text("".join(json.dumps(r) + "\n" for r in [header, *refs]))
        receipt = checked(args.bin / "emucap", "verify-instruction-campaign", index)
        assert receipt["instruction_records"] == total
        binary = Path(handle["binary"])
        observed_hash = hashlib.sha256(binary.read_bytes()).hexdigest()
        assert receipt["runtime"]["emulator_build"] == observed_hash
        if args.native:
            assert binary.resolve() == args.native.resolve()
        result = dict(
            launch_binary=str(binary),
            receipt=receipt,
            initial_park=initial_park,
            elf_entry=entry,
            sleep_dispatches=sleep_count,
            irq_vector_dispatches=irq_count,
            rte_delay_pairs=irq_count,
            initial_counter=counter,
            end_counter=ending,
            final_response=response.hex(),
            launch_origins=st["recording_capability"]["origins"],
        )
        (out / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
        return index, result
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path)
    p.add_argument("--native", type=Path)
    p.add_argument(
        "--parallel",
        action="store_true",
        help="run both independent emulator processes concurrently",
    )
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=[15, 16])
    p.add_argument("--start", type=int, default=30)
    p.add_argument("--keep-archives", action="store_true")
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = (a.bin or a.repo / "target/release").resolve()
    a.output = a.output.resolve()
    a.output.mkdir(exist_ok=False)
    media = a.output / "dual.elf"
    cartridge(media)
    if a.parallel:
        with ThreadPoolExecutor(2) as pool:
            jobs = [pool.submit(one, a, media, part) for part in a.windows]
            runs = [j.result() for j in jobs]
    else:
        runs = [one(a, media, part) for part in a.windows]
    comparison = checked(
        a.bin / "emucap", "compare-instruction-campaigns", runs[0][0], runs[1][0]
    )
    result = dict(
        media_sha256=hashlib.sha256(media.read_bytes()).hexdigest(),
        runs=[r[1] for r in runs],
        comparison=comparison,
    )
    (a.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    if not a.keep_archives:
        for k in a.windows:
            out = a.output / str(k)
            for d in ("bundles",):
                shutil.rmtree(out / d)
            for f in ("requests.jsonl", "campaign.jsonl", "mcp-stderr.log"):
                (out / f).unlink(missing_ok=True)
        media.unlink()


if __name__ == "__main__":
    main()
