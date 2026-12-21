#!/usr/bin/env python3
"""Compare frozen x86 CS:EIP, QEMU TCG icount and virtual time on a generated reset ROM."""

import argparse
import json
import os
from pathlib import Path
import shutil
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def fixture(out, template):
    firmware = out / "firmware"
    firmware.mkdir()
    # Reset vector jumps to FE00 in the same high CS cache. Bootstrap a loop in
    # RAM and enter it with CS=0 so native GDB Z0 takes the same linear address.
    # 0700: INC AX, NOP, JMP short 0700.
    mcpx = bytearray(512)
    setup = bytes.fromhex("c70600074090 c7060207ebfc ea00070000")
    mcpx[:len(setup)] = setup
    mcpx[-16:-13] = bytes.fromhex("e90dfe")
    (firmware / "mcpx_1.0.bin").write_bytes(mcpx)
    (firmware / "Complex_4627.bin").write_bytes(bytes(256 * 1024))
    shutil.copyfile(template, firmware / "xbox_hdd.qcow2")
    disc = out / "blank.iso"
    disc.write_bytes(bytes(65536))
    return firmware, disc


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hdd-template", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--shift", type=int, choices=range(4), default=3)
    parser.add_argument("--repo", type=Path, default=ROOT)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    fw, disc = fixture(out, args.hdd_template)
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(args.repo.resolve()), EMUCAP_EMU_HOME=str(out / "home"),
               EMUCAP_PORT=str(free_port()), EMUCAP_XEMU_FIRMWARE=str(fw),
               EMUCAP_XEMU_QUALIFICATION_SHIFT=str(args.shift))
    w = Witness(out, env, args.repo.resolve() / "target/release/emucap-mcp")
    launch = None

    def row():
        state = w.call("get_state")
        observed = state["processor_observation"]
        assert observed["runtime_generation"] == launch["launch_id"]
        assert observed["pc"] == state["state"]["cpu.eip"]
        assert observed["cs"] == state["state"]["cpu.cs"]
        assert observed["clock"]["unit"] == "tcg_instruction_count"
        return observed

    def assert_same_stop(first, second):
        for key in ("clock", "virtual_clock", "clock_epoch", "pc", "cs", "runtime_generation"):
            assert first[key] == second[key], (first, second)

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("xbox", disc)
        capability = w.call("status")["instruction_count_capability"]
        assert capability["domain"] == "qemu.tcg_icount"
        ns = capability["instruction_ns"]
        assert ns == 1 << args.shift
        before = row()
        assert before["pc"] == 0xFFF0 and before["cs"] == 0xF000
        steps = []
        for expected_pc in (0xFE00, 0xFE06, 0xFE0C, 0x700):
            result = w.call("step", {"unit": "instructions", "count": 1})
            current = row()
            assert_same_stop(result["processor_observation"], current)
            assert current["pc"] == expected_pc
            assert current["clock"]["value"] - before["clock"]["value"] == 1
            assert current["virtual_clock"]["value"] - before["virtual_clock"]["value"] == ns
            steps.append(current)
            before = current
        assert before["cs"] == 0
        snapshot = {"path": str(out / "ram-loop.state")}
        w.call("save_state", snapshot)
        assert_same_stop(row(), before)
        point = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu",
                                              start=0x701, end=0x701, pause_on_hit=True))
        interrupted = w.call("step", {"unit": "instructions", "count": 3})
        assert interrupted["status"] == "interrupted" and interrupted["count"] == 1
        matched = interrupted["processor_observation"]
        event, = w.call("poll_events")["events"]
        assert event["processor_observation"] == matched
        assert matched["boundary"] == "instruction_step_pc_match"
        assert_same_stop(row(), matched)
        w.call("clear_breakpoint", {"id": point["id"]})
        w.call("load_state", snapshot)
        restored = row()
        assert restored["clock"] == before["clock"] and restored["clock_epoch"] > before["clock_epoch"]
        native_bp = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu",
            start=0x701, end=0x701, pause_on_hit=True))
        w.call("resume")
        deadline = time.monotonic() + 5
        while w.call("status")["state"] != "frozen":
            assert time.monotonic() < deadline
            time.sleep(0.01)
        native = row()
        assert native["pc"] == 0x701 and native["cs"] == 0
        assert native["clock"] == matched["clock"]
        assert native["virtual_clock"] == matched["virtual_clock"]
        native_event, = w.call("poll_events")["events"]
        assert native_event["breakpoint_id"] == native_bp["id"]
        assert native_event.get("source") != "instruction_step_pc_match"
        assert "processor_observation" not in native_event
        w.call("clear_breakpoint", {"id": native_bp["id"]})
        # Guest RDTSC returns EDX:EAX. Compare its read boundary to frozen
        # QEMU virtual time over consecutive reads and intervening guest code.
        tsc_samples = []
        w.call("load_state", snapshot)
        w.call("write_memory", {"memory_type": "cpu", "address": 0x700,
                                "hex": "0f31900f31f6e30f310f31ebfe"})
        for pc in (0x700, 0x702, 0x703, 0x705, 0x707, 0x709):
            opening = row()
            assert opening["pc"] == pc
            w.call("step", {"unit": "instructions", "count": 1})
            if pc in (0x700, 0x703, 0x707, 0x709):
                stopped = w.call("get_state")
                regs = stopped["state"]
                tsc = (regs["cpu.edx"] << 32) | regs["cpu.eax"]
                assert regs["cpu.eip"] == pc + 2
                virtual_ns = stopped["processor_observation"]["virtual_clock"]["value"]
                assert tsc == virtual_ns * 733_333_333 // 1_000_000_000, (pc, tsc, virtual_ns)
                tsc_samples.append(dict(pc=pc, tsc=tsc, before=opening,
                                        after=stopped["processor_observation"]))
        # The intervals containing NOP and MUL BL each cost two scheduled
        # instructions (the intervening operation and the next RDTSC).
        times = [sample["after"]["virtual_clock"]["value"] for sample in tsc_samples]
        assert [b - a for a, b in zip(times, times[1:])] == [2 * ns, 2 * ns, ns]
        # Privileged real-mode RDPMC selects counter zero. A known #UD handler
        # records the saved fault IP and number of entries, skips RDPMC and returns.
        w.call("load_state", snapshot)
        for addr, code in [(6 * 4, "40070000"), (0x700, "bc000631c90f33f4"),
                           (0x740, "89e58b4600a3400683460002ff064206cf")]:
            w.call("write_memory", {"memory_type":"cpu", "address":addr, "hex":code})
        w.call("write_memory", {"memory_type":"cpu", "address":0x640, "hex":"00000000"})
        point = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu",
                                              start=0x707, end=0x707, pause_on_hit=True))
        w.call("resume")
        deadline = time.monotonic() + 5
        while w.call("status")["state"] != "frozen":
            assert time.monotonic() < deadline
            time.sleep(0.01)
        rdpmc = w.call("read_memory", {"memory_type":"cpu", "address":0x640, "length":4})["hex"]
        assert row()["pc"] == 0x707 and rdpmc == "05070100", rdpmc
        w.call("clear_breakpoint", {"id":point["id"]})
        # Park an IRQ-masked CPU (CLI; HLT). The native frame timer still runs
        # and warps virtual_ns while the vCPU retires no more guest code.
        w.call("load_state", snapshot)
        w.call("write_memory", {"memory_type":"cpu", "address":0x700, "hex":"faf4ebfe"})
        halted = []
        for _ in range(2):
            advanced = w.call("step", {"unit":"frames", "count":1})
            assert advanced["status"] == "completed"
            halted.append(row())
        assert halted[0]["pc"] == 0x702 and halted[1]["pc"] == 0x702
        assert halted[0]["clock"] == halted[1]["clock"]
        assert halted[1]["virtual_clock"]["value"] > halted[0]["virtual_clock"]["value"]
        w.call("reset")
        reset = row()
        assert reset["clock_epoch"] > native["clock_epoch"] and reset["pc"] == 0xFFF0
        (out / "result.json").write_text(json.dumps(dict(capability=capability, steps=steps,
            step_match=matched, restored=restored, native_exec_stop=native, halted=halted, reset=reset,
            guest_tsc=tsc_samples, rdpmc_fault_frame=rdpmc), indent=2) + "\n")
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
