#!/usr/bin/env python3
"""Check WonderSwan reset, mapper fetches, REP slice re-entry and halted frames."""
import argparse
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from dispatch_window import dispatch_window
from host_identity import host_environment, verify_launch


def write_cartridge(path, string_copy):
    image = bytearray(128 * 1024)

    def put(offset, code):
        data = bytes.fromhex(code)
        image[offset:offset + len(data)] = data

    put(0x1fff0, "ea 0000 00f0")  # Reset far jump to F000:0000.
    put(0x10000, "90 40 b000 e6c2 ea 0010 0020")  # NOP, INC AX, map bank 0.
    put(0x01000, "43 ea 2000 00f0")  # INC BX at 2000:1000.
    put(0x10020, "b001 e6c2 ea 0010 0020")  # Map bank 1 at the same address.
    put(0x11000, "42 ea 3000 00f0")  # INC DX at 2000:1000.
    if string_copy:
        put(0x10030, "b90040 f3aa f4")  # REP STOSB across a frame, then HLT.
    else:
        put(0x10030, "ebfe")
    image[-2:] = (sum(image[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(image)
    return image


def verify(binary, out, executables):
    out.mkdir(parents=True, exist_ok=False)
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(binary, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / "home"),
                           EMUCAP_REPO_ROOT=str(ROOT))
    witness = Witness(out, env, executables / "emucap-mcp")
    results = []
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        for label in ("bank", "repeat", "string"):
            cart = out / (label + ".ws")
            image = write_cartridge(cart, label == "string")
            launch = witness.call("launch", dict(system="wswan", content_path=str(cart),
                                  start_frozen=True, sound=False, display=False))
            try:
                verify_launch(launch, binary)
                status = witness.call("status")

                def record(origin):
                    return dispatch_window(witness.call, executables / "emucap",
                                           bundles, status, origin, "wswan", 2048 if label == "string" else 20)

                receipt, fences, digest, first = record("reset_release")
                if label == "string":
                    checkpoint = out / "rep.mcs"
                    witness.call("save_state", {"path": str(checkpoint)})
                following, next_fences, second_digest, second = record("next_frame_boundary")
                assert fences[1]["clock"] == next_fences[0]["clock"]
                for key in ("epoch", "ordinal"):
                    assert fences[1]["payload"][key] == next_fences[0]["payload"][key]
                rows = [event["payload"] for event in first]
                assert [(r["cs"], r["ip"], r["opcode"]) for r in rows[:3]] == [
                    (0xffff, 0, 0xea), (0xf000, 0, 0x90), (0xf000, 1, 0x40)]
                ticks = [event["clock"]["tick"] for event in first[:4]]
                assert [b - a for a, b in zip(ticks, ticks[1:])] == [7, 3, 1]
                assert [(r["bank2"], r["opcode"]) for r in rows if r["pc"] == 0x21000] == [
                    (0, 0x43), (1, 0x42)]
                assert rows[3]["ax"] == 1
                after_mapping = next(r for r in rows if r["pc"] == 0xf0030)
                assert (after_mapping["bx"], after_mapping["dx"]) == (1, 1)
                for row in rows:
                    pc = row["pc"]
                    assert pc == ((row["cs"] << 4) + row["ip"]) & 0xfffff
                    bank = row["bank2"] if pc >> 16 == 2 else 1
                    assert row["opcode"] == image[(bank << 16) + (pc & 65535)]
                entry = dict(label=label, first=receipt, following=following, seam=fences[1],
                             digest=digest, second_digest=second_digest)
                if label == "string":
                    all_rows = rows + [e["payload"] for e in second]
                    assert len(all_rows) == receipt["instruction_records"] + following["instruction_records"]
                    rep = [r for r in all_rows if r["pc"] == 0xf0033]
                    assert rep[0]["cx"] == 0x4000 and not rep[0]["rep_refetch"]
                    assert all(r["rep_refetch"] == (r["pc"] == 0xf0033) for r in all_rows[all_rows.index(rep[0]) + 1:])
                    assert rows[-1]["rep_refetch"] and second[0]["payload"]["rep_refetch"]
                    assert all(a["cx"] > b["cx"] and a["di"] < b["di"] for a, b in zip(rep, rep[1:]))
                    assert all_rows[-1]["opcode"] == 0xf4 and all_rows[-1]["cx"] == 0
                    assert all_rows[-1]["di"] == 0x4000
                    idle, idle_fences, _, _ = record("next_frame_boundary")
                    assert idle["instruction_records"] == 0
                    assert idle_fences[0]["clock"]["tick"] < idle_fences[1]["clock"]["tick"]
                    witness.call("load_state", {"path": str(checkpoint)})
                    status = witness.call("status")
                    replay, replay_fences, _, replay_rows = record("next_frame_boundary")
                    assert replay_fences[0]["payload"]["epoch"] > next_fences[0]["payload"]["epoch"]
                    assert replay["instruction_records"] == len(second) == len(replay_rows)
                    for expected, actual in zip(second, replay_rows):
                        assert actual["clock"]["tick"] - replay_fences[0]["clock"]["tick"] == (
                            expected["clock"]["tick"] - next_fences[0]["clock"]["tick"])
                        assert actual["payload"]["ordinal"] - replay_fences[0]["payload"]["ordinal"] == (
                            expected["payload"]["ordinal"] - next_fences[0]["payload"]["ordinal"])
                        for key, value in expected["payload"].items():
                            if key not in ("ordinal", "epoch"):
                                assert actual["payload"][key] == value, key
                    entry.update(refetches=len(rep) - 1, idle=idle, restored=replay)
                else:
                    assert len(receipt["chunks"]) > 1 and len(following["chunks"]) > 1
                    assert not any(row["rep_refetch"] for row in rows)
                    if label == "repeat":
                        assert (digest, second_digest) == (results[0]["digest"], results[0]["second_digest"])
                if label == "bank":
                    witness.call("reset")
                    # An unrelated data breakpoint enables the speculative decoder.
                    watch = witness.call("set_breakpoint", dict(memory_type="physical", kind="write",
                                         start=0x1234, end=0x1234, pause_on_hit=False))
                    bp = witness.call("set_breakpoint", dict(memory_type="cpu", kind="exec",
                                      start=1, end=1, pause_on_hit=True))
                    witness.call("step", dict(unit="frames", count=1))
                    hit, = witness.call("poll_events")["events"]
                    observed = witness.call("get_state")["processor_observation"]
                    assert observed == hit["processor_observation"]
                    assert hit["pc"] == 1 and hit["registers"]["CS"] == 0xf000
                    clock = observed["clock"]
                    assert clock["domain"] == status["processor_clock_capability"]["domain"] == "wswan.cpu_cycle"
                    assert (clock["value"], clock["next_dispatch_ordinal"]) == (ticks[2], 2)
                    witness.call("clear_breakpoint", {"id": bp["id"]})
                    witness.call("step", dict(unit="instructions", count=1))
                    stepped = witness.call("get_state")["processor_observation"]["clock"]
                    assert (stepped["value"], stepped["next_dispatch_ordinal"]) == (ticks[3], 3)
                    witness.call("clear_breakpoint", {"id": watch["id"]})
                    entry.update(exec_hit=observed, stepped=stepped)
                results.append(entry)
            finally:
                witness.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        witness.process.close()
    (out / "result.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    verify(args.binary, args.output.resolve(), args.bin.resolve())
