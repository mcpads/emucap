#!/usr/bin/env python3
"""Compare SH-4 pre-dispatch clock and registers on consecutive synthetic ADDs."""

import argparse
import json
import os
from pathlib import Path
import struct
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

ENTRY = 0x8C010000


def write_elf(path, code=None):
    # ADD #1,R0 four times. BRA to entry, NOP in the delay slot.
    if code is None:
        code = struct.pack("<6H", 0x7001, 0x7001, 0x7001, 0x7001, 0xAFFA, 0x0009)
    ident = b"\x7fELF\x01\x01\x01".ljust(16, b"\0")
    header = struct.pack("<16sHHIIIIIHHHHHH", ident, 2, 42, 1, ENTRY, 52, 84,
                         9, 52, 32, 1, 40, 1, 0)
    segment = struct.pack("<8I", 1, 124, ENTRY, ENTRY, len(code), len(code), 5, 2)
    path.write_bytes(header + segment + bytes(40) + code)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flycast", type=Path, help="override the managed launcher binary")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    elf = out / "loop.elf"
    write_elf(elf)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT))
    if args.flycast:
        env.update(FLYCAST_APP=str(args.flycast.resolve()), EMUCAP_EMU_HOME=str(out / "home"))
    else:
        # Use the user's normal managed binary lookup on a fresh session port.
        env.pop("FLYCAST_APP", None)
        env.pop("EMUCAP_FLYCAST_BUILD_HOME", None)
    w = Witness(out, env)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system="dc", content_path=str(elf), sound=False, display=False))
        w.call("pause")
        status = w.call("status")
        assert status["state"] == "frozen", status
        assert status["processor_clock_capability"]["domain"] == "flycast.sh4_interpreter"
        points = [w.call("set_breakpoint", dict(kind="exec", start=addr, end=addr,
                                               memory_type="cpu", pause_on_hit=True))
                  for addr in (ENTRY + 4, ENTRY + 6)]

        def observe():
            stopped = w.call("step", dict(unit="frames", count=3))
            assert stopped["status"] == "interrupted", stopped
            state = w.call("get_state")
            sample = state["processor_observation"]
            assert w.call("get_state")["processor_observation"] == sample
            event, = w.call("poll_events")["events"]
            assert sample["runtime_generation"] == launch["launch_id"]
            assert event["clock"] == sample["clock"] and event["pc"] == sample["pc"]
            assert event["registers"]["r0"] == state["state"]["cpu.r0"]
            return event

        before = observe()
        if before["pc"] == ENTRY + 6:
            before = observe()
        assert before["pc"] == ENTRY + 4
        checkpoint = dict(path=str(out / "before.state"))
        w.call("save_state", checkpoint)
        after = observe()
        assert after["pc"] == ENTRY + 6
        assert after["registers"]["r0"] == (before["registers"]["r0"] + 1) % 2**32
        cycles = after["clock"]["value"] - before["clock"]["value"]
        assert cycles == 8, (before, after)
        assert before["clock"]["clock_epoch"] == after["clock"]["clock_epoch"]
        w.call("load_state", checkpoint)
        replay = observe()
        assert replay["pc"] == after["pc"] and replay["registers"] == after["registers"]
        assert replay["clock"]["value"] == after["clock"]["value"]
        assert replay["clock"]["clock_epoch"] > after["clock"]["clock_epoch"]
        for point in points:
            w.call("clear_breakpoint", {"id": point["id"]})
        w.call("reset")
        assert "processor_observation" not in w.call("get_state")
        advanced = w.call("step", dict(unit="frames", count=3))
        assert advanced["status"] == "completed", advanced
        w.call("set_breakpoint", dict(kind="exec", start=ENTRY + 4, end=ENTRY + 4,
                                      memory_type="cpu", pause_on_hit=True))
        reset = observe()
        assert reset["pc"] == before["pc"]
        assert reset["clock"]["clock_epoch"] > replay["clock"]["clock_epoch"]
        (out / "result.json").write_text(json.dumps(dict(before=before, after=after,
            replay=replay, reset=reset, delta=cycles, launch_id=launch["launch_id"]), indent=2) + "\n")
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
