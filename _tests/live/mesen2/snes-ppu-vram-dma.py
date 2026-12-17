"""Compare a manual mode 1 WRAM-to-VRAM upload with independent bus and port events.

Select a complete incrementing transfer on one channel, starting at the
low port and writing consecutive VRAM bytes. The selected frames must have
no other VRAM writes and must end at a campaign snapshot. The source read
and its destination write need not fall in the same frame or window.

With --pixel FRAME,X,Y, instead cover the map and character bytes of a
selected color input. The interval can include multiple disjoint mode 1
VRAM transfers from WRAM or ROM and intervening transfers to other ports.
"""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import runpy

from recording_archive import digest
from support import ROOT

capture = runpy.run_path(str(Path(__file__).with_name("snes-ppu-lineage.py")))
projection = runpy.run_path(str(Path(__file__).with_name("snes-ppu-projection.py")))


def pixel_writes(point, screen, channel):
    """Identify the exact services that populated every selected map and character byte."""
    assert screen in point["composition"]["color_inputs"], "screen is not a color input"
    layer = point[screen]
    assert layer.get("chr"), "select a tile or sprite"
    words = ([layer["map"]] if "map" in layer else []) + layer["chr"]
    writes = {}
    for word in words:
        for i, lane in enumerate(("low", "high") if "high" in word else ("low",)):
            path = word[lane]
            assert len(path["steps"]) >= 2, "missing VRAM transfer history"
            src, dst = path["steps"][-2:]
            assert src["kind"] in ("rom", "wram") and dst["kind"] == "vram_write"
            assert all(s["channel"] == channel and not s["hdma"] for s in (src, dst))
            assert dst["offset"] == word["offset"] + i and src["target_port"] == dst["bus_address"]
            assert src["ordinal"] == dst["source_ordinal"] and src["ordinal"] < dst["ordinal"]
            assert src["value"] == dst["value"] == (word["value"] >> (8 * i)) & 255
            # A map and a pattern can refer to the same physical VRAM byte.
            witness = writes.setdefault(
                dst["ordinal"], dict(prg_offset=path.get("prg_offset"), read=src, write=dst, uses=[])
            )
            assert witness["read"] == src and witness["write"] == dst
            assert witness["prg_offset"] == path.get("prg_offset")
            witness["uses"].append(dict(reader=word["reader"], lane=lane, frame_row=word["frame_row"]))
    return writes


def upload(root, first, last, channel, block, *, writes=None):
    expected = []
    offsets = []
    pending = None
    frames = Counter()
    terminal = None
    actor = 0x80 | channel
    observed = set()
    for bundle, scope, fixed in projection["members"](root):
        if scope["f_start"] > last or scope["f_end"] <= first:
            continue
        if scope["f_end"] == last + 1:
            terminal = fixed["snapshots/vram.bin"]
        for frame, opening, _, raw in projection["frames"](bundle, block):
            if not first <= frame <= last:
                continue
            for ordinal, row in enumerate(capture["ROW"].iter_unpack(raw), opening["ordinal"] + 1):
                tick, _, packed, offset, owner, value, kind, _ = row
                bus = packed & 0xFFFFFF
                if kind in (1, 2) and packed >> 24 == actor:
                    if writes is not None and owner not in (0x2118, 0x2119):
                        continue
                    assert pending is None and owner in (0x2118, 0x2119)
                    assert (kind == 2 and bus == 0x7E0000 + offset) or (kind == 1 and writes is not None)
                    pending = ordinal, value, offset, kind, owner
                    expected.append((frame, tick, bus, 4, value))
                elif kind == 5:
                    assert packed >> 24 == actor and pending and pending[:2] == (owner, value)
                    assert bus == pending[4]
                    expected.append((frame, tick, bus, 5, value))
                    if writes is not None and ordinal in writes:
                        witness = writes[ordinal]
                        src, dst = witness["read"], witness["write"]
                        assert pending == (
                            src["ordinal"],
                            src["value"],
                            src["offset"],
                            1 if src["kind"] == "rom" else 2,
                            src["target_port"],
                        )
                        assert dst["offset"] == offset
                        for step, op, actual in zip((src, dst), (4, 5), expected[-2:], strict=True):
                            assert actual == (
                                step["frame"],
                                step["master"],
                                step["bus_address"],
                                op,
                                step["value"],
                            )
                        observed.add(ordinal)
                    pending = None
                    offsets.append(offset)
                    frames[frame] += 1
                    assert len(offsets) <= 65536
    assert pending is None and offsets and terminal, "select the whole upload through a terminal snapshot"
    if writes is not None:
        assert observed == writes.keys(), "selected byte came from outside this upload interval"
        assert len(set(offsets)) == len(offsets), "overlapping VRAM writes"
    else:
        assert offsets == list(range(offsets[0], offsets[0] + len(offsets)))
        assert all(s[2] == 0x2118 + (i & 1) for i, s in enumerate(expected[1::2]))
    return expected, offsets, frames, terminal


def compare(bundle, channel, expected, offsets, terminal, *, multiple=False):
    enables, accesses, ports = [], [], []
    vram_active = False
    with (bundle / "events/segment-000.ndjson").open("rb") as stream:
        for sequence, event in enumerate(map(json.loads, stream)):
            assert event["sequence"] == sequence
            p = event["payload"]
            if p.get("channel") != channel or p.get("hdma"):
                continue
            frame, tick = event["frame"], event["clock"]["tick"]
            if event["class"] == "snes_transfer_enable" and p["written_mask"] & (1 << channel):
                vram_active = p["destination"] == 0x2118
                if vram_active:
                    enables.append((tick, p, len(accesses), len(ports)))
                else:
                    assert multiple and p["destination"] != 0x2119
            elif event["class"] == "snes_transfer_access":
                if vram_active:
                    accesses.append((frame, tick, p["bus_address"], p["operation"], p["value"]))
                else:
                    assert multiple and p["bus_address"] not in (0x2118, 0x2119)
            elif event["class"] == "snes_device_port_write" and p["transfer_active"]:
                if vram_active:
                    ports.append((frame, tick, p["port"], p["operation"], p["value"]))
                else:
                    assert multiple and p["port"] not in (0x2118, 0x2119)
    assert accesses == expected and ports == expected[1::2]
    assert enables and (multiple or len(enables) == 1)
    segments = []
    start = 0
    for tick, descriptor, access_at, port_at in enables:
        end = start + (descriptor["size"] or 65536)
        assert access_at == 2 * start and port_at == start and end <= len(offsets)
        assert tick < expected[access_at][1] and descriptor["mode"] == 1
        assert start == 0 or expected[access_at - 1][1] < tick
        assert not any(descriptor[k] for k in ("direction_to_bus_a", "fixed", "decrement"))
        bank = descriptor["source"] & 0xFF0000
        for i, read in enumerate(expected[access_at : 2 * end : 2]):
            assert read[2] == bank | ((descriptor["source"] + i) & 0xFFFF)
            assert offsets[start + i] == offsets[start] + i and ports[start + i][2] == 0x2118 + (i & 1)
        segments.append(
            dict(master=tick, descriptor=descriptor, vram_first=offsets[start], vram_last=offsets[end - 1])
        )
        start = end
    assert start == len(offsets)
    vram = bundle / "snapshots/vram.bin"
    assert digest(vram) == terminal
    memory = vram.read_bytes()
    assert all(memory[off] == port[4] for off, port in zip(offsets, ports, strict=True))
    result = dict(
        accesses=len(accesses),
        port_writes=len(ports),
        split_bytes=sum(a[0] != b[0] for a, b in zip(accesses[::2], ports, strict=True)),
        vram_sha256=terminal,
    )
    if multiple:
        result["transfers"] = segments
    else:
        result.update(descriptor=enables[0][1], vram_first=offsets[0], vram_last=offsets[-1])
    return result


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    for key in ("campaign", "rom", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--first", type=int, required=True)
    parser.add_argument("--last", type=int, required=True, help="inclusive frame at a campaign snapshot")
    parser.add_argument("--channel", type=int, choices=range(8), required=True)
    parser.add_argument("--pixel", metavar="FRAME,X,Y", help="verify map and character uploads for one pixel")
    parser.add_argument("--screen", choices=("main", "sub", "previous_main"))
    args = parser.parse_args()
    if args.screen and not args.pixel:
        parser.error("--screen requires --pixel")
    args.bin, args.rom, args.output = [p.resolve() for p in (args.bin, args.rom, args.output)]
    block = projection["read"](args.campaign / "inputs.json")["block"]
    assert block == projection["POWER"] or block in projection["OUTPUTS"]
    options = ["--pixel", args.pixel] if args.pixel else []
    report = projection["replay"](args.bin / "emucap", args.campaign, args.rom, block, *options)
    assert 1 <= args.first <= args.last < report["f_end"]
    writes = None
    if args.pixel:
        (point,) = report["result"]["pixels"]["examples"]
        assert args.last <= point["frame"] and not point["padding"]
        writes = pixel_writes(point, args.screen or "main", args.channel)
    expected, offsets, frames, terminal = upload(
        args.campaign, args.first, args.last, args.channel, block, writes=writes
    )
    movie = args.campaign / "input.movie"
    data = movie.read_bytes()
    assert hashlib.sha256(data).hexdigest() == report["input_movie_sha256"]
    with capture["session"](args, args.output, args.rom) as (control, status):
        source = args.output / "source.movie"
        source.write_bytes(b"".join(data.splitlines(keepends=True)[: args.last]))
        bundle, manifest, record = capture["record_window"](
            control,
            status,
            args.output,
            args.rom,
            args.last,
            source,
            block=block,
            semantic=True,
            transfer_start=args.first,
            transfer_ports=True,
        )
        assert manifest["runtime"]["launch_id"] == status["runtime_instance"]["launch_id"]
    scope, runtime = manifest["scope"], manifest["runtime"]
    assert scope["origin"] == "reset_release" and (scope["f_start"], scope["f_end"]) == (
        args.first,
        args.last + 1,
    )
    assert runtime["launch_id"] != report["launch_id"]
    assert runtime["runtime_components_sha256"] == report["runtime_components_sha256"]
    assert digest(bundle / "input.movie") == digest(source)
    assert all(c["armed"] and not c["dropped"] for c in manifest["terminal"]["event_classes"])
    for member in manifest["members"]:
        assert digest(bundle / member["path"]) == member["sha256"]
    result = compare(bundle, args.channel, expected, offsets, terminal, multiple=writes is not None)
    if writes:
        result["pixel"] = dict(
            frame=point["frame"],
            x=point["x"],
            y=point["y"],
            bgr555=point["bgr555"],
            screen=args.screen or "main",
            writes=list(writes.values()),
            output_sha256=point["output_sha256"],
        )
    result.update(
        launch_id=runtime["launch_id"],
        manifest_sha256=record["manifest_sha256"],
        campaign_sha256=report["manifest_chain_sha256"],
        writes_by_frame=frames,
    )
    capture["write_json"](args.output / "passed.json", result)
    print(json.dumps(result))


if __name__ == "__main__":
    main()
