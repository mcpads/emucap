#!/usr/bin/env python3
"""Exercise NV2A pending while masked and two real devices sharing master PIC IRQ3."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from pgraph_notification import Witness, free_port


def run(a, root, mode):
    overlap = mode == "overlap"
    restored = mode == "restored_pending"
    root.mkdir()
    code = root / "guest.bin"
    command = ["nasm", "-f", "bin", "-DPIC_MASKED"]
    if overlap or restored:
        command.append("-DPIC_DELAY_UNMASK")
    if overlap:
        command.append("-DPIC_OVERLAP")
    subprocess.run(
        [*command, Path(__file__).with_name("pgraph_notification.asm"), "-o", code],
        check=True,
    )
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo.resolve()),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_XEMU_FIRMWARE=str(a.firmware.resolve()),
    )
    w = Witness(root, env, a.bin / "emucap-mcp")
    host = None
    try:
        w.process.initialize()
        host = w.launch_frozen(
            "xbox", a.content, execution_profile="instruction_recording"
        )
        w.call("step", dict(unit="instructions", count=4))
        w.call(
            "write_memory",
            dict(memory_type="main", address=0x700, hex=code.read_bytes().hex()),
        )
        st = w.call("status")
        assert (
            st["device_observation_capability"]["pic_ownership"]
            == "master_irq3_single_observed_edge_latch"
        )
        previous_irq = None
        if restored:
            # The code polls the actual PCI INTx status; this breakpoint is the
            # first instruction after observing it and precedes PIC unmasking.
            pc = 0x700 + code.read_bytes().index(
                bytes.fromhex("b0f7e621"), 0xC00 - 0x700
            )
            bp = w.call(
                "set_breakpoint",
                dict(
                    kind="exec", memory_type="cpu", start=pc, end=pc, pause_on_hit=True
                ),
            )
            step = w.call("step", dict(unit="frames", count=4))
            assert (
                step["status"] == "interrupted"
                and w.call("get_state")["state"]["cpu.eip"] == pc
            )
            w.call("clear_breakpoint", {"id": bp["id"]})
            before = w.call(
                "debug",
                dict(
                    operation="get_trace",
                    arguments={"count": 1},
                    known_capability_revision=st["capability_revision"],
                ),
            )["device_events"]
            (previous_irq,) = [
                e
                for e in before["events"]
                if e["stage"] == "pic3_input" and e["detail"]["level"]
            ]
            assert (
                previous_irq["detail"]["masked"]
                and previous_irq["detail"]["irr_after"] & 8
            )
            assert all(e["stage"] != "pic3_ack" for e in before["events"])
            state_path = {"path": str(root / "masked.state")}
            w.call("save_state", state_path)
            w.call("load_state", state_path)
        for _ in range(4):
            w.call("step", dict(unit="frames", count=1))
            state = w.call(
                "debug",
                dict(
                    operation="get_trace",
                    arguments={"count": 64},
                    known_capability_revision=st["capability_revision"],
                ),
            )
            snap = state["device_events"]
            assert not snap["overwritten"]
            events = snap["events"]
            if any(
                e["stage"]
                == ("pic3_ack" if overlap or restored else "pgraph_pci_irq_update")
                for e in events
            ):
                break
        if not restored:
            (origin,) = [
                e
                for e in events
                if e["stage"] == "nv2a_pci_assert" and e["parent_sequence"]
            ]
            routes = [
                e
                for e in events
                if e["stage"] == "lpc_irq3_route" and e["detail"]["level"]
            ]

            def line(route):
                return next(
                    e
                    for e in events
                    if e["stage"] == "pic3_input"
                    and e["parent_sequence"] == route["sequence"]
                )

            gpu = line(
                next(e for e in routes if e["parent_sequence"] == origin["sequence"])
            )
            assert gpu["detail"]["masked"] and gpu["detail"]["irr_after"] & 8
        else:
            assert snap["epoch"] > before["epoch"]
            gpu = previous_irq
        ack = [e for e in events if e["stage"] == "pic3_ack"]
        cpu = [
            e
            for e in events
            if e["stage"] == "cpu_hardware_interrupt" and e["detail"]["vector"] == 0x33
        ]
        if overlap:
            smbus = line(next(e for e in routes if e["detail"]["route"] == 13))
            assert smbus["sequence"] < gpu["sequence"] and not (
                smbus["detail"]["irr_before"] & 8
            )
            assert gpu["detail"]["irr_before"] & 8
            assert len(ack) == len(cpu) == 1
            assert (
                ack[0]["parent_sequence"] is None
                and ack[0]["detail"]["ownership"] == "overlapping_inputs"
            )
            assert cpu[0]["parent_sequence"] == ack[0]["sequence"]
            assert any(
                r["pc"] == 0xC40
                and r["ordinal"] == cpu[0]["detail"]["next_dispatch_ordinal"]
                for r in state["trace"]
            )
        elif restored:
            assert len(ack) == len(cpu) == 1
            assert (
                ack[0]["parent_sequence"] is None
                and ack[0]["detail"]["ownership"] == "unknown"
            )
            assert cpu[0]["parent_sequence"] == ack[0]["sequence"]
        else:
            assert not (gpu["detail"]["irr_before"] & 8)
            assert not ack and not cpu
        mem = w.call("read_memory", dict(memory_type="main", address=0x660, length=9))
        assert mem["hex"] == (
            "010000000000100008" if overlap or restored else "000000000000000000"
        )
        return dict(
            server=st["server_build"],
            epoch=snap["epoch"],
            gpu=gpu,
            ack=ack,
            cpu=cpu,
            guest=mem["hex"],
        )
    finally:
        if host:
            w.call("stop", {"launch_id": host["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for arg in ["repo", "bin", "content", "firmware", "output"]:
        p.add_argument("--" + arg, type=Path, required=True)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-pic3-") as d:
        result = {
            name: run(a, Path(d) / name, name)
            for name in ["masked", "overlap", "restored_pending"]
        }
    a.output.write_text(json.dumps(result, indent=2) + "\n")
