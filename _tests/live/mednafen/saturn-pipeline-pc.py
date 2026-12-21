#!/usr/bin/env python3
"""Check SH-2 fetch and decode addresses across frame, instruction and restore stops."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from state_sections import StateSections


def compare_dispatch(index, bios, binary_hash, samples, launch):
    receipt = json.loads(subprocess.check_output(
        [ROOT / "target/release/emucap", "verify-instruction-campaign", index]))
    assert receipt["cpu"] == "sh2_master" and receipt["f_start"] == 0 and receipt["f_end"] >= 2
    assert receipt["runtime"]["emulator_build"] == binary_hash
    assert receipt["runtime"]["launch_id"] != launch["launch_id"]
    assert receipt["runtime"]["content"]["sha256"] == launch["runtime_instance"]["content_identity"]["digest"]
    points, bios_words, delayed = [], 0, 0
    for entry in index.read_text().splitlines()[1:]:
        bundle = index.parent / json.loads(entry)["bundle_path"]
        with (bundle / "events/segment-000.ndjson").open("rb") as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] != receipt["event_class"]:
                    continue
                payload = event["payload"]
                pc = payload["pc"]
                offset = pc - 0x20000000 if pc >= 0x20000000 else pc
                if 0 <= offset < len(bios) - 1:
                    assert payload["opcode"] == int.from_bytes(bios[offset:offset + 2], "big")
                    bios_words += 1
                delayed += int(payload["delay_slot"])
                if event["frame"] == 1 and len(points) < len(samples):
                    sample = samples[len(points)]
                    assert [pc, payload["opcode"]] == sample["decode"]
                    assert event["clock"]["tick"] == sample["tick"]
                    assert all(payload[k] == v for k, v in sample["registers"].items())
                    points.append([pc, payload["delay_slot"]])
    assert len(points) == len(samples) and points[2] == [0x2b6, True]
    assert delayed > 0 and bios_words > 0
    return dict(bios_words=bios_words, delay_slots=delayed, checked_stops=points,
                chain_sha256=receipt["chain_sha256"])


def verify(binary, bios, out, campaign=None):
    image = bios.read_bytes()
    assert hashlib.sha256(image).hexdigest() == "dcfef4b99605f872b6c3b6d05c045385cdea3d1b702906a0ed930df7bcb7deac"
    out.mkdir(parents=True, exist_ok=False)
    with (out / "fixture.bin").open("wb") as track:
        track.truncate(300 * 2048)
    cue = out / "fixture.cue"
    cue.write_text('FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n')
    witness = Witness(out, dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), MEDNAFEN_BIN=str(binary),
                                EMUCAP_MEDNAFEN_FIRMWARE=str(bios.parent),
                                EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_PORT=str(free_port())))
    binary_hash = hashlib.sha256(binary.read_bytes()).hexdigest()

    def sample(name):
        path = out / (name + ".mcs")
        witness.call("save_state", {"path": str(path)})
        state = StateSections(path.read_bytes())
        order = "big" if state.big_endian else "little"
        cpu = state.sections["SH2-M"]
        observation = witness.call("get_state")
        live = observation["state"]
        sample = observation["processor_observation"]
        clock = sample["clock"]
        assert clock["domain"] == "saturn.master_sh2_cycle" and clock["cpu"] == "sh2_master"
        assert clock["valid"] and clock["frame_timestamp"] == int.from_bytes(cpu["timestamp"], order, signed=True)
        row = {}
        for stage, address, pipe, register in (("decode", "PC_ID", "Pipe_ID", "g0.PID"),
                                               ("fetch", "PC_IF", "Pipe_IF", "g0.PIF")):
            pc = int.from_bytes(cpu[address], order)
            opcode = int.from_bytes(cpu[pipe], order) & 0xffff
            assert 0 <= pc <= len(image) - 2
            assert opcode == live[register] & 0xffff
            assert image[pc:pc + 2] == opcode.to_bytes(2, "big"), (name, stage, pc, opcode)
            row[stage] = [pc, opcode]
        assert live["g0.PC"] == row["decode"][0]
        regs = [f"R{i}" for i in range(16)] + ["SR", "GBR", "VBR", "MACH", "MACL", "PR"]
        return dict(**row, tick=clock["value"], local=clock["frame_timestamp"],
                    epoch=sample["clock_epoch"], registers={r.lower(): live["g0." + r] for r in regs})

    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.launch_frozen("saturn", cue, media_members=["fixture.bin", "fixture.sbi"])
        try:
            assert launch["host_build"]["binary_sha256"] == binary_hash
            witness.call("step", {"unit": "frames", "count": 1})
            initial = sample("frame")
            runs, origins = [], []
            for attempt in range(2):
                if attempt:
                    witness.call("load_state", {"path": str(out / "frame.mcs")})
                start = witness.call("get_state")["processor_observation"]
                origins.append(start["clock"]["value"])
                rows = []
                for i in range(4):
                    witness.call("step", {"unit": "instructions", "count": 1})
                    rows.append(sample(f"step-{attempt}-{i}"))
                witness.call("step", {"unit": "frames", "count": 1})
                rows.append(sample(f"following-frame-{attempt}"))
                # A second frame ends after another native timestamp rebase.
                witness.call("step", {"unit": "frames", "count": 1})
                rows.append(sample(f"second-frame-{attempt}"))
                runs.append(rows)
            assert origins == [initial["tick"], 0] and initial["tick"] > 0
            assert runs[1][0]["epoch"] > runs[0][0]["epoch"]
            relative = []
            for start, rows in zip(origins, runs):
                assert all(row["epoch"] == rows[0]["epoch"] for row in rows)
                assert [row["tick"] - start for row in rows[:4]] == [
                    row["local"] - initial["local"] for row in rows[:4]]
                assert rows[-1]["tick"] > rows[-2]["tick"] > rows[3]["tick"]
                relative.append([(r["tick"] - start, r["decode"], r["fetch"], r["local"]) for r in rows])
            assert relative[0] == relative[1]
            witness.call("load_state", {"path": str(out / "frame.mcs")})
            bp = witness.call("set_breakpoint", {"kind": "exec", "memory_type": "physical", "start": 0x2b4, "end": 0x2b4, "pause_on_hit": True})
            witness.call("step", {"unit": "frames", "count": 1})
            hit, = witness.call("poll_events")["events"]
            actual = witness.call("get_state")["processor_observation"]
            assert hit["pc"] == 0x2b4 and hit["processor_observation"] == actual
            assert actual["clock"]["value"] == relative[0][0][0]
            witness.call("clear_breakpoint", {"id": bp["id"]})
            decoded = [row["decode"] for row in [initial, *runs[0][:4]]]
            assert decoded == [[0x2b2, 0x4610], [0x2b4, 0x8ffc], [0x2b6, 0x7304],
                               [0x2b0, 0x2342], [0x2b2, 0x4610]], decoded
            witness.call("step", {"unit": "frames", "count": 1})
            witness.call("reset")
            fresh = witness.call("get_state")["processor_observation"]
            assert fresh["clock"]["valid"] and fresh["clock_epoch"] > actual["clock_epoch"]
            result = dict(reset_observation=fresh, binary_sha256=binary_hash, first_frame=initial, steps=runs, exec_stop=actual)
            if campaign:
                result["dispatch_comparison"] = compare_dispatch(
                    campaign, image, binary_hash, [initial, *runs[0][:4]], launch)
            (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        finally:
            witness.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        witness.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--bios", required=True, type=Path, help="Japanese Sega Saturn 1.01 sega_101.bin")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--campaign-index", type=Path, help="independent same-build master trace starting at frame 0")
    args = parser.parse_args()
    verify(args.binary.resolve(strict=True), args.bios.resolve(strict=True), args.output.resolve(), args.campaign_index)
