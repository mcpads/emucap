#!/usr/bin/env python3
"""Fetch different instructions from RAM and cartridge at the same logical Z80 PC."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path

from processor_clock import ROOT, Witness, free_port
from z80_recording import DOMAIN, FENCE, PROFILES, campaign

SLOT = "msx_z80_slot_instruction"
OLD = "msx_z80_instruction"
TARGET = 0x4120


def cartridge(path):
    # The switch routine lives in page 3. Map page 1 first to that RAM,
    # then to the cartridge's original primary slot on alternating calls.
    stub = bytearray.fromhex(
        "db a8 32 80 d1 "          # Record PPI primary slot register.
        "47 e6 f3 4f 78 0f 0f 0f 0f e6 0c b1 32 81 d1 "
        "78 07 07 e6 03 5f 16 00 21 c1 fc 19 7e 32 82 d1 "  # RAM EXPTBL entry.
        "cb 7f"
    )
    expand = bytes.fromhex(
        "3a ff ff 2f 32 83 d1 "   # Complemented subslot latch of page 3.
        "47 e6 f3 4f 78 0f 0f 0f 0f e6 0c b1 32 ff ff"
    )
    stub.extend((0x28, len(expand)))   # JR Z over secondary selector write.
    stub.extend(expand)
    stub.extend(bytes.fromhex("3a 81 d1 d3 a8 21 3e 5a 22 20 41 3e c9 32 22 41"))
    loop = 0xd000 + len(stub)
    stub.extend(bytes.fromhex(
        "3a 81 d1 d3 a8 cd 20 41 32 84 d1 "  # RAM returns A=5a.
        "3a 80 d1 d3 a8 cd 20 41 78 32 85 d1"  # ROM returns B=a5.
    ))
    stub.extend(b'\xc3' + loop.to_bytes(2, 'little'))
    rom = bytearray(16384)
    rom[:4] = b'AB\x10\x40'
    # DI; copy routine to page 3; transfer control without a BIOS slot switch.
    bootstrap = bytes.fromhex("f3 21 00 42 11 00 d0 01") + len(stub).to_bytes(2, 'little')
    bootstrap += bytes.fromhex("ed b0 c3 00 d0")
    rom[16:16 + len(bootstrap)] = bootstrap
    # Keep tested cartridge code outside the ROM copy source.
    rom[0x120:0x123] = bytes.fromhex("06 a5 c9")
    rom[0x200:0x200+len(stub)] = stub
    path.write_bytes(rom)
    return loop


def verify(args):
    selected = "msx_z80_cartridge_instruction" if args.cartridge_fetch else SLOT
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    media = out / "slots.rom"
    loop = cartridge(media)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out/"home"),
               EMUCAP_REPO_ROOT=str(ROOT))
    if args.firmware:
        env["EMUCAP_OPENMSX_FIRMWARE"] = str(args.firmware.resolve())
    binaries = Path(os.environ.get("EMUCAP_TEST_BIN_DIR", ROOT/"target/release"))
    cli = binaries/"emucap"
    w = Witness(out, env, binaries/"emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system=args.system, content_path=str(media), display=False, sound=False))
        assert launch["profile"]["machine"] == PROFILES[args.system]
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
        advertised = {x["id"] for x in status["recording_capability"]["event_classes"]}
        assert OLD in advertised and selected in advertised
        bp = w.call("set_breakpoint", dict(kind="exec", memory_type="memory", start=loop, end=loop, pause_on_hit=True))
        for _ in range(8):
            step = w.call("step", dict(unit="frames", count=500))
            if step.get("reason") == "breakpoint":
                break
        hit, = w.call("poll_events")["events"]
        assert hit["pc"] == loop, hit
        w.call("clear_breakpoint", dict(id=bp["id"]))
        w.call("step", dict(unit="frames", count=1))
        m = bytes.fromhex(w.call("read_memory", dict(memory_type="memory", address=0xd180, length=6))["hex"])
        assert m[4:] == b'\x5a\xa5' and (m[0] ^ m[1]) & 12, m.hex()
        ram = (m[0] >> 6, bool(m[2] & 128), m[3] >> 6 if m[2] & 128 else 0)
        cart_primary = m[0] >> 2 & 3
        dirs = out / "bundles"
        dirs.mkdir()

        def record(classes, n=1, error=False):
            return w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                          arguments=dict(event_classes=["frame_boundary", FENCE, *classes, "frame_completed"],
                                         origin="next_frame_boundary", frames=n, output_root=str(dirs))), error=error)

        record([selected, OLD], error=True)
        save = str(out/"both-slots.state")
        w.call("save_state", dict(path=save))
        # Reacquire one complete VDP boundary after serialization or restore.
        def capture(classes, parts):
            w.call("step", dict(unit="frames", count=1))
            return [record(classes, n) for n in parts]
        split = capture([selected], [1, 1])
        w.call("load_state", dict(path=save))
        whole = capture([selected], [2])
        w.call("load_state", dict(path=save))
        legacy = capture([OLD], [2])

        summaries = []
        for label, refs, cls in (("split", split, selected), ("whole", whole, selected), ("legacy", legacy, OLD)):
            receipt = campaign(cli, out, label, refs)
            coords = Counter()
            returns = Counter()
            guest = hashlib.sha256()
            slots = hashlib.sha256()
            n = 0
            for ref in refs:
                for f in sorted((Path(ref["bundle_path"])/"events").glob("*.ndjson")):
                    with f.open() as events:
                        for line in events:
                            e = json.loads(line)
                            if e["class"] != cls:
                                continue
                            p = e["payload"]
                            assert e["clock"]["domain"] == DOMAIN
                            n += 1
                            if cls == selected:
                                coord = p.pop("primary_slot"), p.pop("expanded"), p.pop("secondary_slot")
                                slots.update(bytes(coord))
                                if args.cartridge_fetch:
                                    kind = p.pop("source_kind")
                                    offset = p.pop("rom_offset")
                                    assert p.pop("mapper") == 1
                                    if coord == ram:
                                        assert kind == 0 and offset == 0
                                    elif p["pc"] in (TARGET, TARGET + 2):
                                        assert kind == 1 and offset == p["pc"] - 0x4000
                                if p["pc"] == TARGET:
                                    if p["opcode"] == 0x3e:
                                        assert coord == ram, (coord, ram)
                                    else:
                                        assert p["opcode"] == 0x06 and coord[0] == cart_primary
                                    coords[(p["opcode"], *coord)] += 1
                                if p["pc"] == TARGET + 2:
                                    assert p["opcode"] == 0xc9
                                    returns[coord] += 1
                                if p["pc"] >> 14 == 3:
                                    assert coord == ram
                            del p["epoch"], p["ordinal"]
                            guest.update(json.dumps([e["clock"]["tick"], p], sort_keys=True).encode()+b"\n")
            assert n == receipt["instruction_records"]
            if cls == selected:
                assert len(coords) == 2 and min(coords.values()) >= 2, coords
                assert set(returns) == {k[1:] for k in coords} and min(returns.values()) >= 2
            summaries.append(dict(view=label, instructions=n, guest=guest.hexdigest(), slots=slots.hexdigest(),
                                  calls=[[*key, count] for key, count in sorted(coords.items())],
                                  equal_returns=[[*key, count] for key, count in sorted(returns.items())]))
        assert len({x["guest"] for x in summaries}) == 1, summaries
        assert summaries[0]["slots"] == summaries[1]["slots"]
        result = dict(machine=PROFILES[args.system], selector_bytes=m.hex(), views=summaries,
                      native=launch["host_build"], server_build=status["server_build"])
        (out/"result.json").write_text(json.dumps(result, indent=2)+"\n")
    except Exception:
        if launch:
            w.call("status")
        raise
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", required=True, choices=PROFILES)
    parser.add_argument("--cartridge-fetch", action="store_true")
    parser.add_argument("--firmware", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    verify(parser.parse_args())
