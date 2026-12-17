#!/usr/bin/env python3
"""Check a winning SNES sprite against independent CPU, DMA, WRAM and OBJ observations.

Use two new repeatable launches and the original campaign movie. Each launch
uses the indexed-ALU profile up to the selected boundary. The WRAM observer
requires neutral input for the measured interval. For verification choose
a main or sub OBJ whose five OAM bytes were uploaded by manual DMA from
CPU-written WRAM during the interval. The selected frame is the final halt.
"""

import argparse
from collections import Counter, defaultdict
from copy import copy
import hashlib
import json
from pathlib import Path
import runpy
import struct
import zlib

from recording_archive import digest
from snes_display_writers import BLOCK, ROW
from snes_ppu_pixels import frozen_png, verify_screenshot
from support import ROOT

trace = runpy.run_path(str(Path(__file__).with_name("snes-ppu-lineage.py")))
projection = runpy.run_path(str(Path(__file__).with_name("snes-ppu-projection.py")))
COUNTER = [
    "snes_cpu_dispatch",
    "snes_instruction_counter_fence",
    "snes_content_read",
    "snes_transfer_enable",
    "snes_transfer_access",
    "snes_device_port_write",
    trace["OBJ"],
]
WRAM = ["snes_wram_bus_block", "snes_wram_writer_fence"]
BUS = struct.Struct("<QQQQIII4B")
read = projection["read"]


def observe(args, rows):
    first, last, root = args.first, args.frame, args.output
    selected = rows[first - 1 : last]
    neutral = args.record == "wram"
    if neutral:
        assert all(row.split(b":", 1)[1] == b"\n" for row in selected), "WRAM sample requires neutral input"
    with trace["session"](args, root, args.rom) as (control, status):
        (root / "run").mkdir(mode=0o700)
        _, _, previous = trace["record_chunks"](
            control,
            status,
            root / "prefix.jsonl",
            args.rom,
            rows[: first - 1],
            args.window,
            projection["INDEXED_ALU"],
        )
        folder = root / "sample"
        folder.mkdir(mode=0o700)
        source = None if neutral else trace["write_chunk"](folder, selected)
        _, m, _ = trace["record_window"](
            control,
            status,
            folder,
            args.rom,
            len(selected),
            source,
            block=BLOCK,
            continuation=True,
            observations=WRAM if neutral else COUNTER,
        )
        assert previous["scope"]["f_end"] == m["scope"]["f_start"] == first
        assert previous["runtime"]["launch_id"] == m["runtime"]["launch_id"]
        assert m["scope"]["f_end"] == last + 1
        frozen_png(control, root, last + 1)


def bundle(root, ref):
    path = root / ref["bundle_path"]
    assert (
        path.resolve().is_relative_to(root.resolve())
        and digest(path / "manifest.json") == ref["manifest_sha256"]
    )
    m = read(path / "manifest.json")
    terminal = m["terminal"]
    assert m["capture_id"] == path.name and m["counters"]["dropped"] == 0
    assert terminal["publication"] == "published" and terminal["integrity"] == "complete"
    assert terminal["operation_outcome"] == "completed" and terminal["execution_outcome"] == "target_reached"
    assert terminal["final_execution_state"] == "frozen" and terminal["final_frame"] == m["scope"]["f_end"]
    assert m["request"]["terminal_state"]["profile"] == "snes_ppu"
    assert all(c["armed"] and not c["dropped"] for c in terminal["event_classes"])
    for member in m["members"]:
        item = path / member["path"]
        assert item.resolve().is_relative_to(path.resolve()) and digest(item) == member["sha256"]
    return path, m


def movie_bytes(rows, first, last):
    return b"".join(f"{i}:".encode() + row.split(b":", 1)[1] for i, row in enumerate(rows[first - 1 : last]))


def sample(folder, rows, classes, args, report):
    record = read(folder / "sample/record.json")
    assert record["integrity"] == "complete" and record["dropped"] == 0
    pin = record["manifest_sha256"]
    root, m = bundle(folder, dict(bundle_path="sample/" + record["capture_id"], manifest_sha256=pin))
    runtime = m["runtime"]
    stop = read(folder / "stop.json")
    assert stop["stopped"] and stop["processes"]["emulator"]["after"] == "exited"
    assert runtime["launch_id"] == stop["launch_id"] != report["launch_id"]
    assert runtime["content"]["sha256"] == report["media_sha256"]
    assert runtime["runtime_components_sha256"] == report["runtime_components_sha256"]
    assert runtime["execution_profile"]["id"] == "mesen_snes_repeatable"
    assert runtime["server_build"] == runtime["adapter_build"] and not runtime["server_build"].endswith(
        "-dirty"
    )
    assert m["scope"]["origin"] == "next_frame_boundary"
    assert (m["scope"]["f_start"], m["scope"]["f_end"]) == (args.first, args.frame + 1)
    assert [c["id"] for c in m["request"]["event_classes"]] == ["frame_boundary", *classes, "frame_completed"]
    sub = movie_bytes(rows, args.first, args.frame)
    if classes == COUNTER:
        assert (root / "input.movie").read_bytes() == sub
    else:
        assert all(row.endswith(b":") for row in sub.splitlines()) and not m["request"].get("input_movie")
    meta = dict(
        launch=runtime["launch_id"],
        manifest_sha256=pin,
        build=runtime["server_build"],
        prefix_sha256=digest(folder / "prefix.jsonl"),
        png_sha256=digest(folder / "final.png"),
    )
    return root, m, meta


def prefix(folder, rows, runtime, first, halts):
    lines = (folder / "prefix.jsonl").read_text().splitlines()
    assert json.loads(lines[0]) == dict(origin="reset_release", f_start=1, f_end=first)
    cursor = 1
    for line in lines[1:]:
        path, m = bundle(folder, json.loads(line))
        end = m["scope"]["f_end"]
        assert cursor == m["scope"]["f_start"] < end <= first
        assert m["scope"]["origin"] == ("reset_release" if cursor == 1 else "next_frame_boundary")
        assert m["runtime"] == runtime
        assert (path / "input.movie").read_bytes() == movie_bytes(rows, cursor, end - 1)
        halts[end - 1] = trace["terminal_pins"](path, m)
        yield from projection["frames"](path, projection["INDEXED_ALU"], keep_sram=True, keep_alu=True)
        cursor = end
    assert cursor == first


def compare_prefixes(args, rows, samples, masks=()):
    """Check every CPU row, memory service and native fence before the two observations."""
    a, b = {}, {}
    peers = [
        prefix(dir_, rows, m["runtime"], args.first, halts)
        for dir_, (_, m, _), halts in zip((args.counter, args.wram), samples, (a, b), strict=True)
    ]
    sha = hashlib.sha256()
    n = 0
    stops = {}
    selected = []
    for path, scope, fixed in projection["members"](args.campaign):
        if scope["f_start"] > args.frame:
            break
        stops[scope["f_end"] - 1] = {
            k: v for k, v in fixed.items() if k not in ("input.movie", "snapshots/oam.bin")
        }
        for frame, opening, closing, raw, packed in projection["frame_data"](
            path, BLOCK, keep_sram=True, keep_alu=True, keep_pixels=True, project_to=BLOCK
        ):
            if frame > args.frame:
                break
            if masks and frame >= masks[0]["frame"]:
                # Include all later writes through every alias, even an
                # equal-valued overwrite in a different recording window.
                for ordinal, row in enumerate(trace["ROW"].iter_unpack(raw), opening["ordinal"] + 1):
                    if row[6] == 4:
                        for mask in masks:
                            if row[3] == mask["offset"] and row[0] < mask["read"]:
                                mask["last_ordinal"] = ordinal
            if frame >= args.first:
                selected.append((frame, opening, closing, raw, packed))
                continue
            for fence in (opening, closing):
                for key in tuple(fence):
                    if (
                        key in projection["DISPLAY_FIELDS"]
                        or key in projection["OUTPUT_FIELDS"]
                        or key.startswith("power_")
                    ):
                        del fence[key]
            for peer in peers:
                assert next(peer) == (frame, opening, closing, raw), ("independent prefix changed", frame)
            sha.update(raw)
            n += 1
    assert all(next(p, None) is None for p in peers) and n == args.first - 1
    assert [v[0] for v in selected] == list(range(args.first, args.frame + 1))
    assert a[args.first - 1] == b[args.first - 1]
    common = set(a) & set(b)
    for f in common:
        assert a[f] == b[f]
    for halts in a, b:
        for f in set(halts) & set(stops):
            assert halts[f] == stops[f]
    return selected, dict(
        frames=n,
        native_rows_sha256=sha.hexdigest(),
        windows=[len(a), len(b)],
        shared_halts=len(common),
        campaign_halts=[len(halts.keys() & stops.keys()) for halts in (a, b)],
    )


def events(path):
    counts = Counter()
    with (path / "events/segment-000.ndjson").open("rb") as stream:
        for i, line in enumerate(stream):
            e = json.loads(line)
            assert e["sequence"] == i
            counts[e["class"]] += 1
            yield e["class"], e["frame"], e["clock"]["tick"], e["payload"]
    m = read(path / "manifest.json")
    assert counts.total() == m["counters"]["events"]
    assert counts == Counter({c["id"]: c["observed"] for c in m["terminal"]["event_classes"]})


def following_opcode(campaign, frame, closing, instruction):
    """An unserved dispatch requires the next frame's actual opcode service."""
    start, state = instruction
    assert start <= closing["master"]
    for path, scope, _ in projection["members"](campaign):
        if not scope["f_start"] <= frame < scope["f_end"]:
            continue
        for f, opening, end, data in projection["frames"](path, BLOCK, keep_sram=True, keep_alu=True):
            if f != frame:
                continue
            assert all(opening[k] == closing[k] for k in ("master", "epoch", "cpu"))
            tick, n, bus, flags, pc, a, _, op = next(r for r in trace["ROW"].iter_unpack(data) if r[6] == 19)
            assert n == closing["cpu"] + 1 and start < tick <= end["master"]
            assert (pc, bus, a, op) == (state["pc"], state["pc"], state["a"], state["opcode"])
            assert flags == state["ps"] | (int(state["emulation"]) << 8)
            return dict(number=n, tick=tick, pc=pc, opcode=op, frame=f)
    raise AssertionError("missing subsequent opcode service")


def observe_cpu(path, selected, prg, campaign):
    opening, closing = selected[0][1], selected[-1][2]
    instructions, bounds, ports, transfers = [], [], [], []
    enables = {}
    obj = defaultdict(list)
    code = defaultdict(list)
    fetches = []
    # Operands and opcodes are bus observations, independent of decoded instructions.
    for kind, frame, t, p in events(path):
        assert opening["master"] <= t <= closing["master"] or kind.startswith("frame_")
        if kind == "snes_instruction_counter_fence":
            assert p["epoch"] == opening["epoch"] and p["ordinal"] == len(instructions)
            bounds.append((p["closing"], t, p["native_count"]))
        elif kind == "snes_cpu_dispatch":
            assert len(bounds) == 1 and p["ordinal"] == len(instructions) and p["epoch"] == opening["epoch"]
            assert not instructions or instructions[-1][0] < t
            instructions.append((t, p))
        elif kind == "snes_content_read" and p["operation"] in (0, 2, 3):
            assert p["value"] == prg[p["content_offset"]]
            if p["operation"]:
                code[len(instructions) - 1].append((t, p))
        elif kind == "snes_device_port_write" and (
            0x2100 <= p["port"] <= 0x2133
            and p["port"] not in (0x2118, 0x2119, 0x2122)
            or p["port"] in (0x420B, 0x420C)
        ):
            active = p["transfer_active"]
            actor = (0x80 | (0x40 if p["hdma"] else 0) | p["channel"]) if active else 0
            assert p["operation"] == (5 if active else 1)
            ports.append((frame, t, p["port"], p["value"], actor))
        elif kind == "snes_transfer_access":
            transfers.append(
                (
                    frame,
                    t,
                    p["bus_address"],
                    p["value"],
                    0x80 | (0x40 if p["hdma"] else 0) | p["channel"],
                    p["operation"],
                )
            )
        elif kind == "snes_transfer_enable":
            key = t, p["hdma"], p["channel"]
            assert key not in enables
            enables[key] = p
        elif kind == trace["OBJ"]:
            obj[frame, p["scanline"], p["memory_kind"]].append((t, p["address"], p["value"]))
    start, end = bounds
    base = start[2]
    assert start == (False, opening["master"], base)
    assert end == (True, closing["master"], base + len(instructions))
    pending = end[2] - closing["cpu"]
    assert pending in (0, 1)
    previous = [(t, op) for t, op in code[-1] if op["operation"] == 2]
    assert len(previous) == base - opening["cpu"] <= 1
    carried = None
    if previous:
        ((tick, op),) = previous
        assert op["pc"] == op["bus_address"]
        carried = dict(number=base, tick=tick, pc=op["pc"], opcode=op["value"])
    for _, _, _, raw, _ in selected:
        fetches.extend(r for r in trace["ROW"].iter_unpack(raw) if r[6] == 19)
    edges = trace["check_opcode_fetches"](
        opening, closing, fetches, instructions, base, opening_fetch=carried
    )
    if pending:
        assert not code[len(instructions) - 1]
        edges["following_fetch"] = following_opcode(campaign, selected[-1][0] + 1, closing, instructions[-1])
    served = instructions[: len(instructions) - pending]
    for i, (t, s) in enumerate(served):
        # These field probes run code from the cartridge throughout.
        stop = instructions[i + 1][0] if i + 1 < len(instructions) else end[1]
        (fetch, op), *operands = code[i]
        assert t < fetch <= stop and op["operation"] == 2
        assert op["bus_address"] == op["pc"] == s["pc"] and op["value"] == s["opcode"]
        for j, (master, v) in enumerate(operands, 1):
            assert fetch < master <= stop and v["operation"] == 3
            assert v["bus_address"] == s["pc"] + j and v["content_offset"] == op["content_offset"] + j
    cpu = {base + i: (t, p, code[i]) for i, (t, p) in enumerate(served)}
    return (
        dict(first_dispatch=base, dispatches=len(instructions), alu_begins=len(fetches), **edges),
        cpu,
        ports,
        transfers,
        enables,
        obj,
    )


def check_writes(selected, cpu, ports, transfers, enables, obj):
    issued = []
    serviced = []
    calls = {}
    by_line = defaultdict(list)
    counts = Counter()
    for frame, _, closing, _, packed in selected:
        data = zlib.decompress(packed[closing["pixel_bytes"] :])
        rows = list(ROW.iter_unpack(data[: closing["display_rows"] * ROW.size]))
        for i, r in enumerate(rows):
            tick, n, _, _, a, b, c, k, ch, value, aux = r
            if k == 4:
                by_line[frame, a].extend(
                    [(tick, 512 + b // 4, c >> 16), (tick, b * 4, c & 255), (tick, b * 4 + 1, c >> 8 & 255)]
                )
            if k == 5:
                by_line[frame, a].extend([(tick, ch * 4 + 2, value), (tick, ch * 4 + 3, aux)])
            if k == 2:
                serviced.append((frame, tick, a, value, ch, 4))
            if k != 1:
                continue
            port = a & 0xFFFF
            issued.append((frame, tick, port, value, ch))
            calls[tick] = (frame, i + 1, r)
            if ch:
                serviced.append((frame, tick, port, value, ch, 5))
                counts["hdma" if ch & 0x40 else "dma"] += 1
                continue
            counts["cpu"] += 1
            fetch, regs = rows[i - 2 : i]
            assert (fetch[7], regs[7]) == (6, 7)
            dispatch, state, program = cpu[n - 1]
            (master, op), *operands = program
            assert dispatch < master < tick and master == fetch[4] | fetch[5] << 32
            assert (fetch[8], fetch[6], b, aux) == (1, op["content_offset"], state["pc"], state["opcode"])
            assert (fetch[9], fetch[10]) == (state["ps"], int(state["emulation"]))
            assert regs[5] == state["a"] | (state["x"] << 16)
            assert regs[6] == state["y"] | (state["dbr"] << 16)
            assert aux in (0x8C, 0x8D, 0x8E, 0x9C) and len(operands) == 2, "probe expects absolute stores"
            base = int.from_bytes(bytes(v["value"] for _, v in operands), "little") | (state["dbr"] << 16)
            width = 1 if state["ps"] & (0x10 if aux in (0x8C, 0x8E) else 0x20) else 2
            source = {0x8C: state["y"], 0x8D: state["a"], 0x8E: state["x"], 0x9C: 0}[aux]
            assert 0 <= a - base < width and (source >> (8 * (a - base))) & 255 == value
            if port in (0x420B, 0x420C):
                for channel in range(8):
                    d = enables[tick, port == 0x420C, channel]
                    assert d["written_mask"] == value and d["pc"] == b + 3
                counts["enable"] += 1
    assert issued == ports
    assert len(enables) == counts["enable"] * 8 and len(calls) == len(ports)
    # Include the preceding source read for every observed DMA destination.
    expected = []
    for i, v in enumerate(transfers):
        if v[-1] == 5 and 0x2100 <= v[2] <= 0x2133 and v[2] not in (0x2118, 0x2119, 0x2122):
            assert i and transfers[i - 1][-1] == 4
            expected.extend(transfers[i - 1 : i + 1])
    assert serviced == expected
    # Object evaluation adds position reads of its own. At each scanline
    # require every subsequent column fetch in order with identical clocks.
    for (frame, line), required in by_line.items():
        observed = iter(obj[frame, line, 0])
        assert all(row in observed for row in required), ("missing OAM fetch", frame, line)
        counts["matched_oam_reads"] += len(required)
    return dict(counts, ports=len(issued), transfer_accesses=len(serviced)), calls


def check_wram(path, selected, cpu, args, carried):
    # Validate the whole WRAM interval with its own decoder. Its "matches"
    # are opcode fetches from WRAM, unrelated to DMA reads of these bytes.
    result = trace["query"](
        [
            args.bin / "emucap",
            "lookup-snes-wram-writer",
            path,
            "--manifest-sha256",
            digest(path / "manifest.json"),
            "--address",
            "0x7e0000",
        ]
    )
    rows = []
    by_offset = defaultdict(list)
    fetches = 0
    base = next(iter(cpu))
    expected = []
    for f, opening, closing, raw, _ in selected:
        if f == args.first:
            assert all(opening[k] == v for k, v in result["opening"].items())
        if f == args.frame:
            assert all(closing[k] == v for k, v in result["closing"].items())
        for t, n, packed, offset, pc, value, kind, op in trace["ROW"].iter_unpack(raw):
            if kind == 4:
                expected.append((f, t, n, packed & 0xFFFFFF, offset, pc, value, op))
    for kind, frame, _, p in events(path):
        if kind != WRAM[0]:
            continue
        for seq, n, tick, cycle, bus, off, pc, actor, val, op, channel in BUS.iter_unpack(
            bytes.fromhex(p["data"])
        ):
            if not actor:
                if n < base:
                    assert n == base - 1 and not fetches and n == result["opening"]["cpu"]
                    assert bus == pc and val == op
                    assert carried == dict(number=n + 1, tick=tick, pc=pc, opcode=op)
                    carried = None
                    continue
                t, state, program = cpu[n]
                master, opcode = program[0]
                assert n == base + fetches and tick == master and t < tick and bus == pc == state["pc"]
                assert op == val == state["opcode"] and cycle == opcode["cpu_cycle"]
                fetches += 1
            else:
                assert actor in (1, 2) and channel == 0xFF, "probe expects CPU or interrupt WRAM writes"
                entry = (frame, tick, n, bus, off, pc, val, op)
                rows.append(entry)
                by_offset[off].append((seq, actor, entry))
    assert rows == expected and fetches == len(cpu) and carried is None
    return dict(fetches=fetches, writes=len(rows)), by_offset


def last_write(by_offset, offset, before):
    return next(e for e in reversed(by_offset[offset]) if e[2][1] < before)


def cpu_source(path, source, cpu, by_offset):
    step = path["steps"][-1]
    off = source["offset"]
    seq, actor, entry = last_write(by_offset, off, source["service"]["master"])
    f, tick, n, bus, _, pc, value, op = entry
    assert actor == 1 and step["kind"] == "wram_write"
    assert entry == (
        step["frame"],
        step["master"],
        step["dispatch_ordinal"] + 1,
        step["bus_address"],
        step["offset"],
        step["pc"],
        step["value"],
        step["opcode"],
    )
    t, state, program = cpu[n - 1]
    assert (pc, op) == (state["pc"], state["opcode"]) and t < tick
    assert op in (0x95, 0x92) and not state["emulation"], "probe expects native STA dp,X or STA (dp)"
    (_, opcode), (operand_tick, operand) = program
    assert operand_tick < tick
    lane = {"byte": 0, "low": 0, "high": 1}[step["lane"]]
    assert (step["lane"] == "byte") == bool(state["ps"] & 0x20)
    assert state["a"] >> (8 * lane) & 255 == value == source["value"]
    addr = state["d"] + operand["value"]
    if op == 0x95:
        dest = (addr + state["x"]) & 65535
    else:
        assert 0 <= addr < 8191
        low, high = (last_write(by_offset, i, t)[2][6] for i in (addr, addr + 1))
        dest = (state["dbr"] << 16) | (high << 8) | low
    assert bus == dest + lane
    assert off == bus & 0x1FFF and bus & 0x40E000 == 0
    return dict(
        bus=bus,
        offset=off,
        value=value,
        pc=pc,
        opcode=op,
        operand=operand["value"],
        lane=step["lane"],
        prg_offset=opcode["content_offset"],
        dispatch=n - 1,
        master=tick,
        sequence=seq,
    )


def check_point(point, screen, cpu, calls, enables, by_offset, obj):
    display = point["display_writers"]
    sprite = display[screen + "_obj"]
    index = sprite["index"]
    lane = point[screen]
    assert index == lane["oam_index"] and screen in point["composition"]["color_inputs"]
    frame, line = point["frame"], sprite["fetch_scanline"]
    assert point["scanline"] == line + 1
    pos = sprite["position_fetch"]
    att = sprite["attribute_fetch"]
    assert pos["display_row"] < att["display_row"]
    # Bind the final version on each screen to the write visible at draw time.
    at = line * 256 + point["pair_x"]
    visible = {}
    for tick, (f, i, r) in calls.items():
        if f < frame or f == frame and r[3] <= at:
            visible[r[4] & 65535] = (tick, i, r[9])
    controls = {}
    for key, r in display["registers"].items():
        port = int(key, 16)
        if port not in visible:
            continue
        w = r["writer"]
        assert visible[port] == (w["service"]["master"], w["service"]["display_row"], w["value"])
        controls[key] = dict(master=w["service"]["master"], value=w["value"], kind=w["kind"])
    assert {"2100", "2101", "212C", "212D"} <= controls.keys()
    histories = {}
    enabled = None
    for key, off in zip(
        ("x", "y", "tile", "attributes", "high"),
        (4 * index, 4 * index + 1, 4 * index + 2, 4 * index + 3, 512 + index // 4),
        strict=True,
    ):
        byte = sprite["oam"][key]
        w = byte["writer"]
        assert byte["offset"] == off and w["kind"] == "dma" and w["bus_address"] == 0x2104
        assert w["value"] == byte["value"]
        ch = w["channel"]
        service = w["service"]
        f, i, r = calls[service["master"]]
        assert (f, i, r[8], r[9]) == (service["frame"], service["display_row"], 0x80 | ch, w["value"])
        assert r[6] == off
        enable = w["enable"]
        if enabled is None:
            enabled = enable
        assert enabled == enable and enable["bus_address"] == 0x420B and enable["value"] & (1 << ch)
        start = enable["service"]["master"]
        desc = enables[start, False, ch]
        assert desc["mode"] in (0, 2) and desc["destination"] == 0x2104 and desc["size"] == 544
        assert not any(desc[k] for k in ("direction_to_bus_a", "fixed", "decrement"))
        assert start < service["master"] <= pos["master"]
        assert calls[start][2][5] == enable["pc"] and calls[start][2][1] == enable["dispatch_ordinal"] + 1
        source = w["source"]
        assert source["memory_type"] == "snesWorkRam" and source["bus_address"] == desc["source"] + off
        assert source["value"] == w["value"] and source["service"]["master"] + 4 == service["master"]
        history = cpu_source(source["path"], source, cpu, by_offset)
        history.update(read=source["service"]["master"], write=service["master"], oam=off)
        histories[key] = history
    for lo, hi in (("x", "y"), ("tile", "attributes")):
        assert sprite["oam"][lo]["committed_by"] == sprite["oam"][hi]["writer"]
    reads = iter(obj[frame, line, 1])
    for word in lane["chr"]:
        for shift in (0, 1):
            t, address, value = next(
                v for v in reads if v[0] >= att["master"] and v[1] == word["offset"] + shift
            )
            assert value == word["value"] >> (8 * shift) & 255
    assert lane["chr"][0]["offset"] == sprite["chr_byte_offset"]
    return dict(
        frame=frame,
        x=point["x"],
        y=point["y"],
        screen=screen,
        index=index,
        displayed=point["bgr555"],
        column_x=sprite["column_x"],
        chr_byte_offset=sprite["chr_byte_offset"],
        controls=controls,
        enable=enabled,
        bytes=histories,
        position=pos,
        attributes=att,
    )


def compare_observers(args, report, samples, selected):
    (counter, cm, cmeta), (wram, wm, wmeta) = samples
    assert cmeta["launch"] != wmeta["launch"] and cmeta["png_sha256"] == wmeta["png_sha256"]
    pins = trace["terminal_pins"](counter, cm)
    assert pins == trace["terminal_pins"](wram, wm)
    closing = selected[-1][2]
    assert pins["snapshots/oam.bin"] == closing["oam_sha256"]
    assert not closing["output_overscan"], "probe requires a complete visible screenshot"
    verify_screenshot(args.counter / "final.png", closing)
    prg = args.rom.read_bytes()[report["declared_copier_header_bytes"] :]
    stats, cpu, ports, transfers, enables, obj = observe_cpu(counter, selected, prg, args.campaign)
    counts, calls = check_writes(selected, cpu, ports, transfers, enables, obj)
    checked, by_offset = check_wram(wram, selected, cpu, args, stats.get("opening_fetch"))
    result = dict(
        counter=cmeta,
        wram=wmeta,
        dispatches=stats,
        services=counts,
        wram_check=checked,
        pins=pins,
        state_fields=len(read(counter / "terminal-state.json")),
    )
    return result, (cpu, calls, enables, by_offset, obj)


def mask_sources(point):
    """Select TM and TS uploaded by indirect HDMA from a previous CPU copy."""
    items = []
    for key in ("212C", "212D"):
        w = point["display_writers"]["registers"][key]["writer"]
        assert w["kind"] == "hdma" and w["bus_address"] == int(key, 16)
        src = w["source"]
        assert src["memory_type"] == "snesWorkRam" and src["value"] == w["value"]
        load, store = src["path"]["steps"]
        assert load["kind"] == "rom" and store["kind"] == "wram_write"
        assert load["frame"] == store["frame"] and store["offset"] == src["offset"]
        assert load["value"] == store["value"] == w["value"]
        assert load["offset"] == src["path"]["prg_offset"]
        items.append(
            dict(
                port=key,
                frame=store["frame"],
                offset=src["offset"],
                load=load,
                store=store,
                read=src["service"]["master"],
                write=w["service"]["master"],
                enable=w["enable"],
                channel=w["channel"],
                bus=src["bus_address"],
            )
        )
    assert items[0]["frame"] == items[1]["frame"]
    return items


def check_mask_uploads(items, current, earlier, original):
    cpu, calls, enables, _, _ = current
    other, _, _, offsets, _ = earlier
    # A load's final read and the next dispatch may share a master tick.
    # Use event order as well as the clock to bind it to the load.
    reads = {}
    dispatch = next(iter(other)) - 1
    for kind, _, tick, p in events(original):
        if kind == "snes_cpu_dispatch":
            dispatch += 1
        if kind == "snes_content_read" and p["operation"] == 0:
            assert (dispatch, tick) not in reads
            reads[dispatch, tick] = p
    for item in items:
        load, store = item["load"], item["store"]
        assert item["last_ordinal"] == store["ordinal"]
        assert (load["opcode"], store["opcode"]) == (0xB9, 0x85)
        assert load["dispatch_ordinal"] + 1 == store["dispatch_ordinal"]
        t, state, code = other[load["dispatch_ordinal"]]
        u, after, program = other[store["dispatch_ordinal"]]
        assert (state["pc"], state["opcode"]) == (load["pc"], load["opcode"])
        assert (after["pc"], after["opcode"]) == (store["pc"], store["opcode"])
        assert t < load["master"] <= u < store["master"] < item["read"]
        assert state["ps"] & after["ps"] & 0x20 and after["a"] & 255 == store["value"]
        (_, _), (_, lo), (_, hi) = code
        addr = (state["dbr"] << 16) | (hi["value"] << 8) | lo["value"]
        read = reads[load["dispatch_ordinal"], load["master"]]
        assert (addr + state["y"]) & 0xFFFFFF == read["bus_address"] == load["bus_address"]
        assert read["content_offset"] == load["offset"] and read["value"] == load["value"]
        (_, _), (_, operand) = program
        assert (after["d"] + operand["value"]) & 65535 == store["bus_address"]
        _, actor, entry = last_write(offsets, item["offset"], item["read"])
        assert actor == 1 and entry == (
            item["frame"],
            store["master"],
            store["dispatch_ordinal"] + 1,
            store["bus_address"],
            store["offset"],
            store["pc"],
            store["value"],
            store["opcode"],
        )
        enable = item["enable"]
        tick = enable["service"]["master"]
        channel = item["channel"]
        assert enable["bus_address"] == 0x420C and enable["value"] & (1 << channel)
        assert cpu[enable["dispatch_ordinal"]][1]["pc"] == enable["pc"] == calls[tick][2][5]
        desc = enables[tick, True, channel]
        assert desc["hdma_indirect"] and not desc["direction_to_bus_a"] and desc["mode"] == 1
        assert desc["destination"] == 0x212C and desc["hdma_bank"] == item["bus"] >> 16
        assert tick < item["read"] and item["read"] + 4 == item["write"]
        assert calls[item["write"]][2][8] == 0xC0 | channel


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build")
    parser.add_argument("--rom", required=True, type=Path)
    parser.add_argument("--campaign", required=True, type=Path)
    parser.add_argument(
        "--first", required=True, type=int, help="first measured frame after the native prefix"
    )
    parser.add_argument(
        "--frame", required=True, type=int, help="last measured frame, containing the selected OBJ"
    )
    parser.add_argument("--window", type=int, default=20, help="frames per indexed-ALU prefix window")
    parser.add_argument(
        "--record", choices=("counter", "wram"), help="capture one observer in a fresh launch"
    )
    parser.add_argument("--counter", type=Path, help="independent counter observation directory")
    parser.add_argument("--wram", type=Path, help="independent WRAM observation directory")
    parser.add_argument("--mask-counter", type=Path, help="counter observation at the earlier TM/TS copy")
    parser.add_argument("--mask-wram", type=Path, help="WRAM observation at the earlier TM/TS copy")
    parser.add_argument("--screen", choices=("main", "sub"), default="main")
    parser.add_argument("--x", type=int)
    parser.add_argument("--y", type=int)
    parser.add_argument(
        "--output", required=True, type=Path, help="new recording directory or new comparison JSON"
    )
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.bin = args.bin.resolve()
    args.rom = args.rom.resolve()
    if args.output.exists():
        parser.error("choose a new output")
    identity = read(args.campaign / "inputs.json")
    movie = args.campaign / "input.movie"
    rows = trace["movie_rows"](movie, identity["frames"])
    assert (
        identity["block"] == BLOCK
        and identity["media"] == digest(args.rom)
        and identity["movie"] == digest(movie)
    )
    assert 1 < args.first <= args.frame <= len(rows) and args.window > 0
    if args.record:
        observe(args, rows)
        return
    if None in (args.counter, args.wram, args.x, args.y):
        parser.error("comparison requires --counter, --wram, --x and --y")
    if bool(args.mask_counter) != bool(args.mask_wram):
        parser.error("use --mask-counter and --mask-wram together")
    index = args.campaign / "campaign.jsonl"
    passed = read(args.campaign / "passed.json")
    assert digest(index) == passed["index_sha256"]
    cli = args.bin / "emucap"
    report = trace["query"](
        [
            cli,
            "lookup-snes-ppu-lineage-campaign",
            index,
            "--movie-sha256",
            identity["movie"],
            "--rom",
            args.rom,
            "--pixel",
            f"{args.frame},{args.x},{args.y}",
        ]
    )
    assert report["event_block"] == BLOCK and report["origin"] == "reset_release"
    assert report["manifest_chain_sha256"] == passed["manifest_chain_sha256"]
    (point,) = report["result"]["pixels"]["examples"]
    assert (point["frame"], point["x"], point["y"]) == (args.frame, args.x, args.y)

    def compare(options, masks=()):
        samples = [
            sample(path, rows, classes, options, report)
            for path, classes in [(options.counter, COUNTER), (options.wram, WRAM)]
        ]
        selected, previous = compare_prefixes(options, rows, samples, masks)
        receipt, observations = compare_observers(options, report, samples, selected)
        receipt["prefix"] = previous
        return receipt, observations, samples[0][0]

    masks = mask_sources(point) if args.mask_counter else []
    result, observations, _ = compare(args, masks)
    result["point"] = check_point(point, args.screen, *observations)
    if masks:
        early = copy(args)
        early.first = early.frame = masks[0]["frame"]
        assert 1 < early.frame < args.first
        early.counter, early.wram = args.mask_counter, args.mask_wram
        prior, earlier, original = compare(early)
        assert len({r[k]["launch"] for r in (result, prior) for k in ("counter", "wram")}) == 4
        check_mask_uploads(masks, observations, earlier, original)
        result["mask_copy"] = dict(prior, transfers=masks)
    result.update(
        manifest_chain_sha256=report["manifest_chain_sha256"],
        media_sha256=report["media_sha256"],
        native_rows_sha256=report["native_rows_sha256"],
        input_movie_sha256=report["input_movie_sha256"],
        cli_sha256=digest(cli),
        launch=report["launch_id"],
    )
    with args.output.open("x") as f:
        print(json.dumps(result, indent=2), file=f)
    print(json.dumps(dict(verified=args.frame, object=result["point"]["index"], **result["services"])))


if __name__ == "__main__":
    main()
