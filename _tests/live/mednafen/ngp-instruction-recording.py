#!/usr/bin/env python3
"""Verify TLCS900H register banks, timer accounting, RAM execution and restored dispatch."""
import argparse
import json
from host_identity import host_environment, verify_launch, verify_bundle_host
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from dispatch_window import dispatch_window

ENTRY = 0x200100
RAM = 0x4100
SOURCE = 0x200200


def write_cartridge(path):
    image = bytearray(64 * 1024)
    image[0x1c:0x20] = ENTRY.to_bytes(4, "little")
    image[0x23] = 0x10
    image[0x24:0x30] = b"EMUCAP TRACE"
    code = bytes.fromhex("""
        00
        40 78 56 34 12
        0c
        40 ef cd ab 89
        0d
        31 20 00
        42 00 41 00 00
        43 00 02 20 00
        83 11
        1b 00 41 00
    """)
    image[0x100:0x100 + len(code)] = code
    image[0x200:0x203] = bytes.fromhex("00 68 fe")  # NOP, JR T to self in copied RAM.
    path.write_bytes(image)
    return image


def verify_first(rows, image):
    ops = [event["payload"] for event in rows]
    assert [op["pc"] - ENTRY for op in ops[:10]] == [0, 1, 6, 7, 12, 13, 16, 21, 26, 28]
    assert [op["pc"] for op in ops[10:13]] == [RAM, RAM + 1, RAM + 1]
    for op in ops:
        offset = op["pc"] - 0x200000 if op["pc"] >= ENTRY else 0x200 + op["pc"] - RAM
        assert op["opcode"] == image[offset]
    assert (ops[2]["xwa0"], ops[2]["xwa1"], (ops[2]["sr"] >> 8) & 3) == (0x12345678, 0, 0)
    assert (ops[4]["xwa0"], ops[4]["xwa1"], (ops[4]["sr"] >> 8) & 3) == (0x12345678, 0x89abcdef, 1)
    assert (ops[8]["xbc0"], ops[8]["xde0"], ops[8]["xhl0"]) == (32, RAM, SOURCE)
    assert (ops[9]["xbc0"], ops[9]["xde0"], ops[9]["xhl0"]) == (0, RAM + 32, SOURCE + 32)
    ticks = [e["clock"]["tick"] for e in rows[:13]]
    # Main Emulate sends the low byte of the interpreter charge to updateTimers.
    assert [b - a for a, b in zip(ticks, ticks[1:])] == [2, 5, 2, 5, 2, 3, 5, 5,
                                                          (10 + 14 * 32) & 255, 7, 2, 8]
    return ticks


def verify(binary, out):
    out.mkdir(parents=True, exist_ok=False)
    bundles = out / "bundles"
    bundles.mkdir()
    cart = out / "bank-copy.ngc"
    image = write_cartridge(cart)
    env = host_environment(binary, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / "home"),
               EMUCAP_REPO_ROOT=str(ROOT))
    witness = Witness(out, env)
    results = []
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        for attempt in range(2):
            launch = witness.call("launch", dict(system="ngp", content_path=str(cart), start_frozen=True,
                                                  sound=False, display=False))
            try:
                verify_launch(launch, binary)
                status = witness.call("status")

                def record(origin):
                    output = dispatch_window(witness.call, ROOT / "target/release/emucap",
                                           bundles, status, origin, "ngp", 24, relative_to_start=True)
                    verify_bundle_host(bundles / output[0]["capture_id"], launch)
                    return output

                first, fences, digest, samples = record("reset_release")
                assert fences[0]["payload"]["ordinal"] == fences[0]["clock"]["tick"] == 0
                ticks = verify_first(samples, image)
                save = out / "completed-frame.mcs"
                if attempt == 0:
                    witness.call("save_state", {"path": str(save)})
                following, next_fences, next_digest, _ = record("next_frame_boundary")
                for key in ("ordinal", "epoch"):
                    assert fences[1]["payload"][key] == next_fences[0]["payload"][key]
                assert fences[1]["clock"] == next_fences[0]["clock"]
                assert len(first["chunks"]) > 1 and len(following["chunks"]) > 1
                result = dict(first=first, following=following, seam=fences[1], digest=digest,
                              next_digest=next_digest, ticks=ticks)
                if attempt == 0:
                    witness.call("load_state", {"path": str(save)})
                    status = witness.call("status")
                    replay, replay_fences, replay_digest, _ = record("next_frame_boundary")
                    assert replay_fences[0]["payload"]["epoch"] > next_fences[0]["payload"]["epoch"]
                    assert replay["instruction_records"] == following["instruction_records"]
                    assert replay_digest == next_digest
                    restored_ticks = replay_fences[1]["clock"]["tick"] - replay_fences[0]["clock"]["tick"]
                    original_ticks = next_fences[1]["clock"]["tick"] - next_fences[0]["clock"]["tick"]
                    assert restored_ticks == original_ticks
                    witness.call("reset")
                    bp = witness.call("set_breakpoint", dict(kind="exec", memory_type="cpu",
                                      start=ENTRY + 7, end=ENTRY + 7, pause_on_hit=True))
                    witness.call("step", dict(unit="frames", count=1))
                    hit, = witness.call("poll_events")["events"]
                    observation = witness.call("get_state")["processor_observation"]
                    assert hit["pc"] == ENTRY + 7 and hit["processor_observation"] == observation
                    assert hit["registers"]["RFP"] == 1 and hit["registers"]["XWA"] == 0
                    clock = observation["clock"]
                    assert clock["domain"] == status["processor_clock_capability"]["domain"] == "ngp.scheduler_tick"
                    assert (clock["value"], clock["next_dispatch_ordinal"]) == (ticks[3], 3)
                    witness.call("clear_breakpoint", {"id": bp["id"]})
                    witness.call("step", dict(unit="instructions", count=1))
                    clock = witness.call("get_state")["processor_observation"]["clock"]
                    assert (clock["value"], clock["next_dispatch_ordinal"]) == (ticks[4], 4)
                    result.update(restored=replay, hit=observation)
                else:
                    assert (digest, next_digest) == (results[0]["digest"], results[0]["next_digest"])
                results.append(result)
            finally:
                witness.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        witness.process.close()
    (out / "result.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="Pin a native binary (default: use managed discovery)")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    verify(args.binary, args.output.resolve())
