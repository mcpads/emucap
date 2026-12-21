#!/usr/bin/env python3
"""Compare SH-2 serviced uncached RAM transfers with both independent dispatch archives."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import saturn_vdp_guest as guest
from host_identity import host_environment, verify_launch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port

BASE = 0x26001040
SLAVE_ALIAS = 0x27101040
MASTER_WORD, SLAVE_WORD, COMPETING = 0x11223344, 0x8899AABB, 0x55AA55AA


def firmware(root, competing, masked=False):
    fw, cue, _, _ = guest.build(root, masked=masked)
    rom = bytearray(fw.read_bytes())
    for start, slave in [(guest.MASTER_IRQ, False), (guest.SLAVE_IRQ, True)]:
        c = guest.Code(rom, start)
        if slave:
            c.load(1, 0xFFFFFE11)
            c.emit(0x6010, 0xE000, 0x2100)
        if slave and competing:
            c.store(SLAVE_ALIAS, COMPETING, 4)
        c.load(1, SLAVE_ALIAS if slave else BASE)
        c.emit(0x6012)
        c.load(2, guest.RAM + (0x54 if slave else 0x50))
        c.emit(0x2202)
        c.store(SLAVE_ALIAS if slave else BASE, SLAVE_WORD if slave else MASTER_WORD, 4)
        if not slave:
            c.store(0x01000000, 0, 2)
            c.store(0x05FE00A0, 0xBFFE, 4)
        c.emit(0x002B, 0x0009)
        c.finish()
        assert c.pc <= start + 0x80
    fw.write_bytes(rom)
    return fw, cue


def snapshot(w):
    resp = w.call(
        "debug",
        dict(
            operation="get_trace",
            known_capability_revision=w.call("status")["capability_revision"],
            arguments=dict(count=256),
        ),
    )
    s = resp["shared_longwords"]
    assert s["format"] == "saturn_shared_longwords_v1" and s["capacity"] == 256
    assert s["clock_domains"] == [
        "saturn.master_sh2_cycle",
        "saturn.slave_active_cycle",
    ]
    assert s["between_frames"] and s["valid"] and s["unknown"] == 0, s
    assert s["next"] == sum(s[lane][2] + s[lane][3] for lane in ("master", "slave"))
    return s


def interval(before, after, frames):
    assert after["frame"] == before["frame"] + frames
    assert (
        after["epoch"] == before["epoch"] and after["first_retained"] <= before["next"]
    )
    rows = [row for row in after["rows"] if row[0] >= before["next"]]
    assert [r[0] for r in rows] == list(range(before["next"], after["next"]))
    for lane_id, lname in enumerate(("master", "slave")):
        for direction in (0, 1):
            assert (
                sum(r[1] == lane_id and r[8] == direction for r in rows)
                == after[lname][2 + direction] - before[lname][2 + direction]
            )
    return rows


def run(a, root, fw, cue, cpu, parts):
    root.mkdir()
    env = host_environment(
        a.binary,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw.parent),
        EMUCAP_SATURN_JP_BIOS=str(fw),
    )
    lane = ("master", "slave")[cpu]
    op = "saturn_" + lane + "_instruction"
    w = Witness(root, env, a.bin / "emucap-mcp")
    h = None
    accesses = []
    counts = 0
    owners = {}
    try:
        w.process.initialize()
        h = w.launch_frozen("saturn", cue, media_members=["field.bin", "field.sbi"])
        verify_launch(h, a.binary)
        before = snapshot(w)
        assert before["next"] == 0
        for frames in parts:
            rec = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary",
                        frames=frames,
                        output_root=str(root),
                        event_classes=[
                            "frame_boundary",
                            op,
                            op + "_fence",
                            "frame_completed",
                        ],
                    ),
                ),
            )
            assert rec["integrity"] == "complete", rec
            bundle = Path(rec["bundle_path"])
            proof = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        bundle,
                        "--manifest-sha256",
                        rec["manifest_sha256"],
                    ]
                )
            )
            seen = 0
            for member in sorted((bundle / "events").glob("*.ndjson")):
                for line in member.open():
                    e = json.loads(line)
                    if e["class"] == op:
                        p = e["payload"]
                        owners[p["ordinal"]] = (e["clock"]["tick"], p)
                        seen += 1
            assert proof["instruction_records"] == seen
            counts += seen
            after = snapshot(w)
            rows = interval(before, after, frames)
            for seq, lane_id, ordinal, tick, pc, opcode, addr, value, write in rows:
                assert addr == (BASE, SLAVE_ALIAS)[lane_id]
                if lane_id == cpu:
                    t, p = owners[ordinal]
                    assert (t, p["pc"], p["opcode"]) == (tick, pc, opcode)
                    n = (opcode >> 8) & 15
                    m = (opcode >> 4) & 15
                    assert opcode & 0xF00F == (0x2002 if write else 0x6002)
                    assert p["r" + str(n if write else m)] == addr
                    if write:
                        assert p["r" + str(m)] == value
            accesses += rows
            before = after
            shutil.rmtree(bundle)
        rom = fw.read_bytes()
        for _, lane_id, ordinal, _, pc, opcode, _, word, write in accesses:
            if lane_id != cpu:
                continue
            assert int.from_bytes(rom[pc : pc + 2], "big") == opcode
            if not write:
                nxt = owners[ordinal + 1][1]
                assert (
                    nxt["pc"] == pc + 2 and nxt["r" + str((opcode >> 8) & 15)] == word
                )
        mem = w.call(
            "read_memory", dict(memory_type="workramh", address=0x1050, length=8)
        )
        return accesses, mem["hex"], counts
    finally:
        if h:
            w.call("stop", {"launch_id": h["launch_id"]})
        w.process.close()


def compare(a, root, competing):
    root.mkdir()
    fw, cue = firmware(root, competing)
    runs = [
        run(a, root / (str(cpu) + name), fw, cue, cpu, parts)
        for cpu in (0, 1)
        for name, parts in [("split", [2, 2]), ("whole", [4])]
    ]
    assert all(r[:2] == runs[0][:2] for r in runs)
    rows, ram, _ = runs[0]
    expected = []
    last = 0
    for _ in range(4):
        expected.extend([(0, 0, last), (0, 1, MASTER_WORD)])
        if competing:
            expected.append((1, 1, COMPETING))
        expected.extend(
            [(1, 0, COMPETING if competing else MASTER_WORD), (1, 1, SLAVE_WORD)]
        )
        last = SLAVE_WORD
    assert [(r[1], r[8], r[7]) for r in rows] == expected, rows
    # The debugger exposes bytes in guest bus order for workramh.
    assert bytes.fromhex(ram) == SLAVE_WORD.to_bytes(4, "big") + (
        COMPETING if competing else MASTER_WORD
    ).to_bytes(4, "big"), ram
    return dict(
        reads=sum(not r[8] for r in rows),
        writes=sum(r[8] for r in rows),
        guest_ram=ram,
        master_dispatch=runs[0][2],
        slave_dispatch=runs[2][2],
        stream_sha256=hashlib.sha256(
            json.dumps(rows, separators=(",", ":")).encode()
        ).hexdigest(),
        first_field=rows[: 5 if competing else 4],
    )


def masked_control(a, root):
    root.mkdir()
    fw, cue = firmware(root, competing=False, masked=True)
    counts = []
    for lane in (0, 1):
        rows, ram, dispatched = run(a, root / str(lane), fw, cue, lane, [2])
        assert not rows and bytes.fromhex(ram) == bytes(8) and dispatched > 0
        counts.append(dispatched)
    return dict(fields=2, reads=0, writes=0, dispatches=counts)


def loss_control(a, root, fw, cue):
    root.mkdir()
    env = host_environment(
        a.binary,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw.parent),
        EMUCAP_SATURN_JP_BIOS=str(fw),
    )
    w = Witness(root, env, a.bin / "emucap-mcp")
    h = None
    try:
        w.process.initialize()
        h = w.launch_frozen("saturn", cue, media_members=["field.bin", "field.sbi"])
        before = snapshot(w)
        for _ in range(8):
            w.call("step", dict(unit="frames", count=10))
        after = snapshot(w)
        assert (
            after["first_retained"] > before["next"]
            and len(after["rows"]) == after["capacity"]
        )
        try:
            interval(before, after, 80)
        except AssertionError:
            pass
        else:
            raise AssertionError("overwritten shared RAM history was admitted")
        w.call("step", dict(unit="frames", count=1))
        recovery = interval(after, snapshot(w), 1)
        assert len(recovery) == 4
        return dict(
            fields=80,
            total=after["next"],
            unavailable=after["first_retained"],
            recovered=len(recovery),
        )
    finally:
        if h:
            w.call("stop", {"launch_id": h["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for param in ["repo", "bin", "output"]:
        p.add_argument("--" + param, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="saturn-shared-") as d:
        res = {
            k: compare(a, Path(d) / k, c)
            for k, c in [("single", False), ("competing", True)]
        }
        res["masked"] = masked_control(a, Path(d) / "masked")
        fw = Path(d) / "single" / "saturn-vdp-sh2.bin"
        res["eviction"] = loss_control(
            a, Path(d) / "eviction", fw, fw.parent / "field.cue"
        )
    a.output.write_text(json.dumps(res, indent=2) + "\n")
