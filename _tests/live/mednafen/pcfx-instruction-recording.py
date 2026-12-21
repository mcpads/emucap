#!/usr/bin/env python3
"""Verify PC-FX BIOS dispatch, frame rebasing and a multi-frame RAM bit-string fixture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from dispatch_window import dispatch_window
from state_sections import StateSections

RESET = 0xfffffff0
BIOS_BASE = 0xfff00000
ENTRY, SOURCE, DEST, LENGTH = 0x10000, 0x40000, 0x100000, 0x80000


def write_disc(out, accurate):
    # The maintained core selects accurate timing for particular TOCs. Use the
    # Chip Chan Kick track layout from its gamedb.inc with generated sparse data.
    starts = [0, 5128, 66911, 68734, 73420, 78046, 83671, 103981, 123333, 139735,
              143207, 145857, 158775, 177806, 194978, 195667, 197608, 198320,
              203445, 221182, 237322, 256767, 257949, 274921] if accurate else [0, 300]
    data_track = 2 if accurate else 1
    tracks, members = [], ["fixture.sbi"]
    for number, (start, end) in enumerate(zip(starts, starts[1:]), 1):
        data = number == data_track
        name = f"track-{number:02}.bin"
        members.append(name)
        with (out / name).open("wb") as stream:
            if data:
                stream.write(b"PC-FX:Hu_CD-ROM")
            stream.truncate((end - start) * (2048 if data else 2352))
        mode = "MODE1/2048" if data else "AUDIO"
        tracks.append(f'FILE "{name}" BINARY\n  TRACK {number:02} {mode}\n    INDEX 01 00:00:00\n')
    cue = out / "fixture.cue"
    cue.write_text("".join(tracks))
    return cue, members


def bitstring_state(checkpoint, destination):
    # Build a controlled RAM execution case from a real completed-frame save.
    state = StateSections(checkpoint.read_bytes())
    cpu = state.sections["V810"]
    order = "big" if state.big_endian else "little"
    cpu["PC"] = ENTRY.to_bytes(4, order)
    for field in ("Halted", "in_bstr", "have_src_cache", "have_dst_cache"):
        cpu[field] = bytes(len(cpu[field]))
    regs = bytearray(32 * 4)
    for i, value in ((28, LENGTH * 8), (29, DEST), (30, SOURCE)):
        regs[4*i:4*i + 4] = value.to_bytes(4, order)
    cpu["P_REG"] = bytes(regs)
    sysregs = bytearray(cpu["S_REG"])
    sysregs[20:24] = (0x8000).to_bytes(4, order)  # Mask external interrupt acceptance.
    sysregs[96:100] = bytes(4)                   # Disable instruction cache.
    cpu["S_REG"] = bytes(sysregs)
    ram = bytearray(state.sections["MAIN"]["RAM"])
    ram[ENTRY:ENTRY + 6] = bytes.fromhex("0b7c 0068 008a")  # MOVBSU, HALT, BR .
    pattern = bytes(range(256)) * (LENGTH // 256)
    ram[SOURCE:SOURCE + LENGTH] = pattern
    ram[DEST:DEST + LENGTH] = bytes(LENGTH)
    state.sections["MAIN"]["RAM"] = bytes(ram)
    destination.write_bytes(state.encode())
    return pattern


def pending_irq_state(fixture, destination):
    state = StateSections(fixture.read_bytes())
    order = "big" if state.big_endian else "little"
    # Restore a pending level-8 request and an interruptible CPU at ENTRY.
    irq = state.sections["IRQ"]
    for name, value in (("InterruptAsserted", 1), ("InterruptMask", 0x7e), ("InterruptPriority", 0)):
        irq[name] = value.to_bytes(len(irq[name]), order)
    cpu = state.sections["V810"]
    cpu["ilevel"] = (8).to_bytes(len(cpu["ilevel"]), order)
    sysregs = bytearray(cpu["S_REG"])
    sysregs[20:24] = bytes(4)
    cpu["S_REG"] = bytes(sysregs)
    destination.write_bytes(state.encode())


def verify(binary, bios, out, accurate):
    out.mkdir(parents=True, exist_ok=False)
    cue, members = write_disc(out, accurate)
    image = bios.read_bytes()
    bundles = out / "bundles"
    bundles.mkdir()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_PORT=str(free_port()),
               EMUCAP_REPO_ROOT=str(ROOT), MEDNAFEN_BIN=str(binary), EMUCAP_PCFX_BIOS=str(bios))
    witness = Witness(out, env)
    results = []
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        for attempt in range(2):
            launch = witness.launch_frozen("pcfx", cue, media_members=members)
            try:
                assert launch["host_build"]["binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()

                def record(origin):
                    return dispatch_window(witness.call, ROOT / "target/release/emucap", bundles,
                                           witness.call("status"), origin, "pcfx", 48, relative_to_start=True)

                first, fences, digest, samples = record("reset_release")
                rows = [e["payload"] for e in samples]
                ticks = [e["clock"]["tick"] for e in samples]
                assert rows[0]["pc"] == RESET and rows[0]["ordinal"] == fences[0]["payload"]["ordinal"] == 0
                assert rows[0]["accurate"] == accurate
                assert rows[0]["r0"] == 0 and rows[0]["psw"] == 0x8000 and rows[0]["pir"] == 0x8100
                for op in rows:
                    assert op["r0"] == 0
                    if op["pc"] >= BIOS_BASE:
                        offset = op["pc"] - BIOS_BASE
                        assert op["opcode"] == int.from_bytes(image[offset:offset+2], "little")
                assert len({op["pc"] for op in rows if op["pc"] >= BIOS_BASE}) >= 4
                assert ticks[-1] > ticks[0]
                checkpoint = out / "frame.mcs"
                if attempt == 0:
                    witness.call("save_state", {"path": str(checkpoint)})
                following, next_fences, next_digest, _ = record("next_frame_boundary")
                assert fences[1]["clock"] == next_fences[0]["clock"]
                for key in ("epoch", "ordinal"):
                    assert fences[1]["payload"][key] == next_fences[0]["payload"][key]
                report = dict(first=first, following=following, seam=fences[1], digest=digest,
                              following_digest=next_digest, accurate=rows[0]["accurate"])
                if attempt == 0:
                    witness.call("load_state", {"path": str(checkpoint)})
                    replay, limits, replay_digest, _ = record("next_frame_boundary")
                    assert limits[0]["payload"]["epoch"] > next_fences[0]["payload"]["epoch"]
                    assert replay["instruction_records"] == following["instruction_records"]
                    assert replay_digest == next_digest
                    witness.call("reset")
                    bp = witness.call("set_breakpoint", dict(kind="exec", memory_type="cpu", start=RESET,
                                                              end=RESET, pause_on_hit=True))
                    witness.call("step", {"unit": "frames", "count": 1})
                    hit, = witness.call("poll_events")["events"]
                    before = witness.call("get_state")["processor_observation"]
                    assert before == hit["processor_observation"] and hit["pc"] == RESET
                    assert before["clock"]["domain"] == "pcfx.v810_clock"
                    assert before["clock"]["next_dispatch_ordinal"] == 0
                    witness.call("clear_breakpoint", {"id": bp["id"]})
                    witness.call("step", {"unit": "instructions", "count": 1})
                    after = witness.call("get_state")["processor_observation"]["clock"]
                    assert after["value"] - before["clock"]["value"] == ticks[1] - ticks[0]
                    assert after["next_dispatch_ordinal"] == 1

                    # Leave the suspended V810 callback before a frame-to-frame restore.
                    witness.call("step", {"unit": "frames", "count": 1})
                    fixture = out / "bitstring.mcs"
                    pattern = bitstring_state(checkpoint, fixture)
                    witness.call("load_state", {"path": str(fixture)})
                    bit_ops, bit_frames, ended = [], [], False
                    for _ in range(12):
                        trace, limits, _, events = record("next_frame_boundary")
                        bit_frames.append(trace["instruction_records"])
                        bit_ops.extend(e["payload"] for e in events)
                        assert limits[1]["clock"]["tick"] > limits[0]["clock"]["tick"]
                        if any(op["pc"] == ENTRY + 2 for op in bit_ops):
                            if trace["instruction_records"] == 0:
                                ended = True
                                break
                    assert ended and bit_frames[0] == 1, bit_frames
                    assert [(op["pc"], op["opcode"]) for op in bit_ops[:2]] == [(ENTRY, 0x7c0b), (ENTRY + 2, 0x6800)]
                    assert bit_ops[1]["r28"] == 0
                    assert len(bit_ops) == 2, "masked HALT dispatched fallthrough code"
                    completed = out / "bitstring-end.mcs"
                    witness.call("save_state", {"path": str(completed)})
                    ram = StateSections(completed.read_bytes()).sections["MAIN"]["RAM"]
                    assert ram[DEST:DEST + LENGTH] == pattern
                    pending = out / "pending-irq.mcs"
                    pending_irq_state(fixture, pending)
                    witness.call("load_state", {"path": str(pending)})
                    _, limits, _, events = record("next_frame_boundary")
                    vector = events[0]["payload"]
                    assert vector["ordinal"] == limits[0]["payload"]["ordinal"] == 0
                    assert (vector["pc"], vector["eipc"], vector["ecr"]) == (0xfffffe80, ENTRY, 0xfe80)
                    assert vector["eipsw"] == 0 and vector["psw"] == 0x95000
                    report["first_irq_dispatch"] = [vector["pc"], vector["eipc"], vector["ordinal"]]
                    status = witness.call("status")
                    frame = witness.call("debug", dict(operation="record_window",
                        known_capability_revision=status["capability_revision"], arguments=dict(frames=1,
                        origin="next_frame_boundary", event_classes=["frame_boundary"], output_root=str(bundles))))
                    manifest = json.loads((Path(frame["bundle_path"]) / "manifest.json").read_bytes())
                    assert frame["integrity"] == "complete"
                    limits = manifest["request"]["limits"]
                    assert (limits["max_events"], limits["max_bytes"]) == (100000, 64 * 1024 * 1024)
                    report.update(replayed=replay["instruction_records"], bitstring_frames=bit_frames,
                                  reset_step_ticks=after["value"] - before["clock"]["value"])
                else:
                    assert digest == results[0]["digest"] and next_digest == results[0]["following_digest"]
                results.append(report)
            finally:
                witness.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        witness.process.close()
    (out / "result.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--bios", type=Path, required=True, help="PC-FX 1.00 BIOS")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--accurate", action="store_true", help="use a generated TOC that selects accurate V810 mode")
    args = parser.parse_args()
    verify(args.binary.resolve(strict=True), args.bios.resolve(strict=True), args.output.resolve(), args.accurate)
