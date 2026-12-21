#!/usr/bin/env python3
"""Verify PC-98 IA-32 CPU work charges, event capture and epoch separation."""
import argparse
import json
import os
from pathlib import Path
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port


def fixture(out):
    firmware = out / "firmware"
    firmware.mkdir()
    # The pinned profile supplies its own reset and bootstrap code. These
    # original blank files meet the host's firmware inventory requirement.
    (firmware / "bios.rom").write_bytes(bytes(0x18000))
    (firmware / "font.rom").write_bytes(bytes(0x80000))
    disk = out / "blank.hdi"
    size = 512 * 16 * 4 * 8
    header = bytearray(4096)
    struct.pack_into("<6I", header, 8, len(header), size, 512, 16, 4, 8)
    disk.write_bytes(header + bytes(size))
    return disk, firmware


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--core", type=Path, required=True)
    parser.add_argument("--build-info", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    media, firmware = fixture(out)
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_NP2KAI_CORE=str(args.core.resolve()),
        EMUCAP_NP2KAI_BUILD_INFO=str(args.build_info.resolve()),
        EMUCAP_NP2KAI_FIRMWARE=str(firmware),
    )
    witness = Witness(out, env)
    launch = None

    def step(count=1):
        return witness.call("step", dict(unit="instructions", count=count))

    def sample():
        state = witness.call("get_state")
        observed = state["processor_observation"]
        assert observed["pc"] == state["state"]["cpu.pc"] and observed["clock"]["valid"]
        assert observed["runtime_generation"] == launch["launch_id"]
        return observed

    def debug(operation, arguments):
        revision = witness.call("debug", dict(operation="describe"))[
            "capability_revision"
        ]
        return witness.call(
            "debug",
            dict(
                operation=operation,
                known_capability_revision=revision,
                arguments=arguments,
            ),
        )

    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.call(
            "launch",
            dict(
                system="pc98",
                pc98_backend="np2kai",
                content_path=str(media),
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        status = witness.call("status")
        assert status["processor_clock_capability"]["domain"] == "np2kai.ia32_work"
        before = sample()
        assert before["pc"] == 0xFFFF0
        batch = witness.call(
            "read_memory_batch",
            {"ranges": [{"memory_type": "ram", "address": 0, "length": 1}]},
        )
        assert batch["boundary"]["clocks"][1] == before["clock"]
        state = {"path": str(out / "entry.state")}
        witness.call("save_state", state)
        assert sample() == before
        debug("set_trace", {"enabled": True})
        breakpoint = witness.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="cpu",
                start=before["pc"],
                end=before["pc"],
                pause_on_hit=True,
            ),
        )
        stopped = step()
        assert stopped["status"] == "interrupted" and sample() == before, stopped
        event = witness.call("poll_events")["events"][0]["processor_observation"]
        assert (
            event["boundary"] == "pre_instruction" and event["clock"] == before["clock"]
        )
        witness.call("clear_breakpoint", {"id": breakpoint["id"]})
        assert step()["status"] == "completed"
        after = sample()
        trace = debug("get_trace", {"count": 4})
        assert (
            trace["dropped"] == 0
            and trace["trace"][-1]["processor_observation"] == event
        )
        delta = after["clock"]["value"] - before["clock"]["value"]
        # The pinned bootstrap installs a 16-bit far JMP to FD80:0000.
        # Its real-mode native handler explicitly debits 11 modeled cycles.
        assert after["pc"] == 0xFD800 and delta == 11
        assert after["clock_epoch"] == before["clock_epoch"]
        debug("set_trace", {"enabled": False})
        witness.call("load_state", state)
        restored = sample()
        assert (
            restored["pc"] == before["pc"]
            and restored["clock_epoch"] > after["clock_epoch"]
        )
        step()
        replay = sample()
        assert (
            replay["pc"] == after["pc"]
            and replay["clock"]["value"] - restored["clock"]["value"] == delta
        )
        witness.call("step", {"unit": "frames", "count": 1})
        frame = sample()
        assert (
            frame["clock_epoch"] == replay["clock_epoch"]
            and frame["clock"]["value"] > replay["clock"]["value"]
        )
        witness.call("reset")
        reset = sample()
        assert reset["clock_epoch"] > frame["clock_epoch"]
        (out / "result.json").write_text(
            json.dumps(
                dict(
                    before=before,
                    after=after,
                    event=event,
                    delta=delta,
                    restored=restored,
                    replay=replay,
                    frame=frame,
                    reset=reset,
                    core_build=json.loads(args.build_info.read_text()),
                ),
                indent=2,
            )
            + "\n"
        )
    finally:
        try:
            if launch:
                witness.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            witness.process.close()


if __name__ == "__main__":
    main()
