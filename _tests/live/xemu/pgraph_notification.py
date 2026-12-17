#!/usr/bin/env python3
"""Match the NV2A producer hooks to a generated DMA notification and real x86 IRQ handler."""

import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def main(a):
    out = a.output.resolve()
    out.mkdir(parents=True)
    code = out / "notification.bin"
    subprocess.run(
        ["nasm", "-f", "bin", Path(__file__).with_suffix(".asm"), "-o", code],
        check=True,
    )
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_REPO_ROOT=str(a.repo.resolve()),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_XEMU_FIRMWARE=str(a.firmware.resolve()),
    )
    w = Witness(out, env, (a.bin or a.repo.resolve() / "target/release") / "emucap-mcp")
    session = None

    def debug(op, args):
        return w.call(
            "debug",
            {
                "operation": op,
                "arguments": args,
                "known_capability_revision": w.call("status")["capability_revision"],
            },
        )

    try:
        w.process.initialize()
        session = w.launch_frozen(
            "xbox", a.content, execution_profile="instruction_recording"
        )
        w.call("step", {"unit": "instructions", "count": 4})
        w.call(
            "write_memory",
            {"memory_type": "main", "address": 0x700, "hex": code.read_bytes().hex()},
        )
        bp = w.call(
            "set_breakpoint",
            {
                "kind": "exec",
                "memory_type": "cpu",
                "start": 0xC00,
                "end": 0xC00,
                "pause_on_hit": True,
            },
        )
        w.call("step", {"unit": "frames", "count": 1})
        assert w.call("get_state", {"groups": ["cpu"]})["state"]["cpu.eip"] == 0xC00
        w.call("clear_breakpoint", {"id": bp["id"]})
        state = {"path": str(out / "before-notification.json")}
        w.call("save_state", state)
        caps = w.call("status")["device_observation_capability"]
        captures = []
        for run in ["first", "restored"]:
            if run == "restored":
                w.call("load_state", state)
            before = debug("get_trace", {"count": 1})["device_events"]
            for _ in range(4):
                w.call("step", {"unit": "frames", "count": 1})
                trace = debug("get_trace", {"count": 64})
                snap = trace["device_events"]
                if any(
                    e["stage"] == "cpu_hardware_interrupt"
                    and e["detail"]["vector"] == 0x33
                    for e in snap["events"]
                    if e["sequence"] >= before["next_sequence"]
                ):
                    break
            assert (
                snap["epoch"] == before["epoch"]
                and snap["first_sequence"] <= before["next_sequence"]
            )
            events = [
                e for e in snap["events"] if e["sequence"] >= before["next_sequence"]
            ]
            by = {e["stage"]: e for e in events}
            for child, parent in [
                ("fifo_pull_attempt", "dma_put_kick"),
                ("nv097_method", "fifo_pull_attempt"),
                ("pgraph_pending", "nv097_method"),
                ("pgraph_pci_irq_update", "pgraph_pending"),
            ]:
                assert (
                    by[child]["parent_sequence"] == by[parent]["sequence"]
                    and by[parent]["sequence"] < by[child]["sequence"]
                )
            put, pull, method, pending, pci, irq = [
                by[n]
                for n in (
                    "dma_put_kick",
                    "fifo_pull_attempt",
                    "nv097_method",
                    "pgraph_pending",
                    "pgraph_pci_irq_update",
                    "cpu_hardware_interrupt",
                )
            ]
            assert (
                put["cpu_relation"] == "executing_cpu_dispatch"
                and put["last_cpu_dispatch"]["pc"] == 0xC00
            )
            assert (
                put["detail"]["dma_put"] == 8
                and put["detail"]["dma_get"] == 0
                and put["detail"]["channel"] == 0
            )
            assert pull["detail"]["dma_get"] == 4 and pull["detail"]["dma_put"] == 8
            assert (
                method["detail"]["method"] == 0x100
                and method["detail"]["parameter"] == 2
            )
            assert (
                pending["detail"]["pgraph_pending"] == 0x100000
                and pci["detail"]["pmc_pending"] == 0x1000
            )
            assert (
                pci["detail"]["assertion_edge"]
                and not pci["detail"]["pci_irq_disabled"]
            )
            assert all(
                e["cpu_relation"] == "latest_cpu_sample"
                for e in (pull, method, pending, pci)
            )
            assert irq["detail"]["vector"] == 0x33
            if caps["version"] >= 2:
                ack = by["pic3_ack"]
                line = next(e for e in events if e["sequence"] == ack["parent_sequence"])
                route = next(e for e in events if e["sequence"] == line["parent_sequence"])
                origin = by["nv2a_pci_assert"]
                assert origin["parent_sequence"] == pending["sequence"]
                assert route["parent_sequence"] == origin["sequence"] and route["detail"]["route"] == 10
                assert line["stage"] == "pic3_input" and not line["detail"]["masked"]
                assert ack["detail"]["ownership"] == "single_input" and ack["detail"]["cpu_pic_vector_read"]
                assert irq["parent_sequence"] == ack["sequence"]
            else:
                assert irq["parent_sequence"] is None
            row = next(
                r
                for r in trace["trace"]
                if r["ordinal"] == irq["detail"]["next_dispatch_ordinal"]
            )
            assert row["pc"] == 0xC40 and row["opcode_bytes"] == "a1080740fd"
            assert row["clock"]["tick"] >= irq["detail"]["icount"]
            assert all(e["sequence"] >= before["next_sequence"] for e in events)
            mem = w.call(
                "read_memory", {"memory_type": "main", "address": 0x650, "length": 4}
            )
            assert mem["hex"] == "02000000", mem
            frame = w.call("read_memory", {"memory_type": "main", "address": 0x654, "length": 21})
            eip, cs, eflags, calls, pending_bits, pic_isr = struct.unpack("<IIIIIB", bytes.fromhex(frame["hex"]))
            assert pending_bits == 0x100000 and pic_isr == 1 << 3
            assert cs == 8 and eflags & 0x200 and calls == 1, (eip, cs, eflags, calls)
            handler = [r for r in trace["trace"] if r["ordinal"] >= row["ordinal"]]
            index = next(i for i, r in enumerate(handler) if r["opcode_bytes"] == "cf")
            returned = handler[index+1]
            assert returned["ordinal"] == handler[index]["ordinal"] + 1
            assert returned["pc"] == eip and (eip, returned["opcode_bytes"]) in [(0xc0a,"f4"), (0xc0b,"ebfd")]
            # 0025 fixed x86 dispatch cells: EFLAGS=16, ESP=23, CS=31.
            def cells(dispatch):
                return struct.unpack("<145I", bytes.fromhex(dispatch["cells_le"]))

            entry_state, iret_state, resumed_state = map(cells, [row, handler[index], returned])
            assert not entry_state[16] & 0x200
            assert (resumed_state[31], resumed_state[16]) == (cs, eflags)
            assert entry_state[23] == iret_state[23] == resumed_state[23] - 12
            captures.append(
                {
                    "run": run,
                    "epoch": snap["epoch"],
                    "events": events,
                    "handler": row,
                    "return_frame": [eip, cs, eflags],
                    "handler_pgraph_pending": pending_bits,
                    "handler_pic_isr": pic_isr,
                    "iretd": handler[index],
                    "returned": returned,
                    "marker": mem["hex"],
                }
            )
        assert captures[0]["epoch"] != captures[1]["epoch"]
        # Three hundred empty PUTs leave the GPU idle while overflowing the observation ring.
        w.call("load_state", state)
        w.call(
            "write_memory",
            {
                "memory_type": "main",
                "address": 0xC00,
                "hex": "b92c010000c705400080fd00000000e2f4f4ebfd",
            },
        )
        w.call("step", {"unit": "frames", "count": 1})
        overflow = debug("get_trace", {"count": 1})["device_events"]
        assert overflow["next_sequence"] - overflow["epoch_begin_sequence"] == 300
        assert overflow["overwritten"] == 44 and len(overflow["events"]) == 256
        assert all(e["stage"] == "dma_put_kick" for e in overflow["events"])
        (out / "result.json").write_text(
            json.dumps(
                {
                    "captures": captures,
                    "retained": len(overflow["events"]),
                    "overwritten": overflow["overwritten"],
                },
                indent=2,
            )
            + "\n"
        )
    finally:
        if session:
            w.call("stop", {"launch_id": session["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ["content", "firmware", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path)
    main(p.parse_args())
