#!/usr/bin/env python3
"""Compare long joint 68000/Z80 campaigns with guest-observed bus handoffs."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import struct
import subprocess

HERE = Path(__file__).resolve().parent
JOINT = runpy.run_path(str(HERE / "md-scheduler-recording.py"))
Z80 = runpy.run_path(str(HERE / "md-z80-recording.py"))
OP, FENCE = JOINT["VIEWS"]["joint"]
WRITE, READ, AFTER = 0x304, 0x30A, 0x310


def fixture(path):
    Z80["cartridge"](path, "active")
    rom = bytearray(path.read_bytes())
    struct.pack_into(">I", rom, 30 * 4, 0x300)
    release = struct.pack(">HHI", 0x33FC, 0, 0xA11100) + bytes.fromhex("60fe")
    assert rom.count(release) == 1
    n = rom.index(release) + 8
    # D0 requests alternate ownership on each VBlank; enable IRQ and stop between handlers.
    setup = bytes.fromhex("7000 33fc 8174 00c0 0004 46fc 2000 4e72 2000 60fa")
    rom[n : n + len(setup)] = setup
    # EORI.W #$100,D0; MOVE.W D0,BUSREQ; MOVE.W BUSACK,D1; RTE.
    handler = bytes.fromhex("0a40 0100 33c0 00a1 1100 3239 00a1 1100 4e73")
    rom[0x300 : 0x300 + len(handler)] = handler
    struct.pack_into(
        ">H",
        rom,
        0x18E,
        sum(v[0] for v in struct.iter_unpack(">H", rom[0x200:])) & 65535,
    )
    path.write_bytes(rom)


def inspect(summary):
    sequence = hashlib.sha256()
    requests = acks = held_gaps = z80_rows = 0
    examples = {}
    previous = None
    pending = None
    requested = None
    held = False
    post_ack_z80 = 0
    released_intervals_with_z80 = 0
    field = -1
    for member in summary["bundles"]:
        path = Path(member["bundle_path"])
        for seg in sorted((path / "events").glob("*.ndjson")):
            with seg.open() as rows:
                for event in map(json.loads, rows):
                    p = event["payload"]
                    if event["class"] == FENCE:
                        if p["closing"] and requested is not None:
                            assert (
                                p["bus_requested"] == requested
                                and not p["reset_asserted"]
                            ), p
                        continue
                    if event["class"] != OP:
                        continue
                    ord_ = p["ordinal"]
                    tick = event["clock"]["tick"]
                    if previous is not None:
                        assert ord_ == previous + 1
                    previous = ord_
                    if p["cpu_id"] == 1:
                        assert not held, ("Z80 dispatch while bus held", p)
                        z80_rows += 1
                        if requested is False and pending is None:
                            post_ack_z80 += 1
                        continue
                    pc = p["pc"]
                    if pc not in (WRITE, READ, AFTER):
                        continue
                    raw = bytes.fromhex(p["state_le"])
                    d0, d1 = struct.unpack_from("<II", raw, 10)
                    if pc == WRITE:
                        assert p["opcode"] == 0x33C0 and pending is None
                        if requested is False:
                            assert post_ack_z80 > 0
                            released_intervals_with_z80 += 1
                        post_ack_z80 = 0
                        assert event["frame"] == (field + 1 if field >= 0 else 1)
                        field = event["frame"]
                        requested = bool(d0 & 0x100)
                        assert requested == (requests % 2 == 0)
                        # The dispatch is pre-handler. Release ends the verified held interval.
                        if held:
                            assert not requested
                            held_gaps += 1
                        held = False
                        pending = [ord_, tick]
                        requests += 1
                    elif pc == READ:
                        assert p["opcode"] == 0x3239 and len(pending) == 2
                        pending.extend([ord_, tick])
                    else:
                        assert p["opcode"] == 0x4E73 and len(pending) == 4
                        ack = (d1 >> 8) & 1
                        assert ack == 1 - int(requested), (p, ack, requested)
                        record = [event["frame"], requested, *pending, ord_, tick, ack]
                        sequence.update(JOINT["compact"](record))
                        examples.setdefault(str(requested), record)
                        pending = None
                        acks += 1
                        held = requested
    assert requests == acks and acks > 1 and held_gaps > 0 and z80_rows > 0
    return dict(
        released_intervals_with_z80=released_intervals_with_z80,
        requests=requests,
        guest_acks=acks,
        completed_held_gaps=held_gaps,
        z80_dispatches=z80_rows,
        sha256=sequence.hexdigest(),
        examples=examples,
    )


def run(a):
    a.output.mkdir(parents=True, exist_ok=False)
    cart = a.output / "handoff.md"
    fixture(cart)
    summaries = []
    for name, n in [("split", a.window), ("whole", 2 * a.window)]:
        folder = a.output / name
        result = JOINT["session"](a, folder, cart, 0, "joint", [n] * (a.frames // n))
        observed = inspect(result)
        summaries.append(
            dict(
                observed=observed,
                counts=result["counts"],
                ties=result["ties"],
                lane_hashes=result["lanes"],
                host_build=result["host_build"],
            )
        )
    assert summaries[0] == summaries[1]
    observed = summaries[0]["observed"]
    assert observed["requests"] == a.frames - 1
    assert (
        observed["completed_held_gaps"]
        == observed["released_intervals_with_z80"]
        == (a.frames - 2) // 2
    )
    cli = a.bin / "emucap"
    first, second = (a.output / view / "campaign.jsonl" for view in ("split", "whole"))
    compare = json.loads(
        subprocess.check_output([cli, "compare-instruction-campaigns", first, second])
    )
    for name, window in [("first", a.window), ("second", 2 * a.window)]:
        span = compare[name]
        assert span["origin"] == "next_frame_boundary" and [
            span["f_start"],
            span["f_end"],
        ] == [0, a.frames]
        assert span["windows"] == a.frames // window
        lanes = span["md_scheduler"]
        assert span["start"]["ordinal"] == 0 and span["end"]["ordinal"] == sum(
            summaries[0]["counts"]
        )
        for i, lane in enumerate(["m68k", "z80"]):
            assert (
                lanes["start"][lane]["ordinal"] == 0
                and lanes["end"][lane]["ordinal"] == summaries[0]["counts"][i]
            )
    lines = first.read_text().splitlines()
    assert len(lines) >= 4
    bad = a.output / "split/bad.jsonl"
    bad.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    check = subprocess.run(
        [cli, "verify-instruction-campaign", bad], capture_output=True, text=True
    )
    assert check.returncode and "seam" in check.stderr.lower(), check.stderr
    proof = dict(
        frames=a.frames,
        windows=[a.window, 2 * a.window],
        cartridge_sha256=hashlib.sha256(cart.read_bytes()).hexdigest(),
        comparison=compare,
        measurements=summaries[0],
        removed_window_error=check.stderr.strip(),
    )
    (a.output / "proof.json").write_text(json.dumps(proof, indent=2) + "\n")
    if not a.keep:
        for view in ("split", "whole"):
            shutil.rmtree(a.output / view)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--repo", type=Path, default=JOINT["ROOT"])
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--window", type=int, default=120)
    p.add_argument("--keep", action="store_true")
    a = p.parse_args()
    if a.window < 1 or a.frames < 4 * a.window or a.frames % (2 * a.window):
        p.error("require whole paired windows and at least four short windows")
    run(a)
