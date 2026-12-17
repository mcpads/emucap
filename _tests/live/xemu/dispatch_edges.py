#!/usr/bin/env python3
"""Exercise real-mode x86 dispatch, exception entry, REP slices and HLT idle on the generated reset ROM."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ["firmware", "content", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    a = p.parse_args()
    d = a.output.resolve()
    d.mkdir(parents=True, exist_ok=False)
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_XEMU_FIRMWARE=str(a.firmware.resolve()),
    )
    w = Witness(d, env)
    launched = None

    def debug(op, args):
        st = w.call("status")
        return w.call(
            "debug",
            {
                "operation": op,
                "known_capability_revision": st["capability_revision"],
                "arguments": args,
            },
        )

    def trace():
        return debug("get_trace", {"count": 64})["trace"]

    def write(pc, data):
        w.call(
            "write_memory", {"memory_type": "main", "address": pc, "hex": data.hex()}
        )

    try:
        w.process.initialize()
        w.call("bootstrap")
        launched = w.launch_frozen("xbox", a.content, execution_profile="instruction_recording")
        w.call("step", {"unit": "instructions", "count": 7})
        first = trace()
        assert [(r["pc"], r["opcode_bytes"]) for r in first] == [
            (0xFFFFFFF0, "e90dfe"),
            (0xFFFFFE00, "c70600074090"),
            (0xFFFFFE06, "c7060207ebfc"),
            (0xFFFFFE0C, "ea00070000"),
            (0x700, "40"),
            (0x701, "90"),
            (0x702, "ebfc"),
        ]
        assert [r["ordinal"] for r in first] == list(range(7))
        assert [r["clock"]["tick"] for r in first] == list(range(1, 8))
        pre_edges = {"path": str(d / "before-edges.state")}
        w.call("save_state", pre_edges)
        # Install real-mode interrupt vectors and edit code already executed by TCG.
        write(0x30 * 4, struct.pack("<HH", 0x720, 0))
        write(6 * 4, struct.pack("<HH", 0x730, 0))
        write(0x720, bytes.fromhex("40 cf"))
        write(0x730, bytes.fromhex("89e5 83460002 cf"))
        code = bytes.fromhex("fa b90300 bf0009 b05a f3aa cd30 0f0b e9") + struct.pack(
            "<h", 0xFFE - (0x700 + 18)
        )
        write(0x700, code)
        write(0xFFE, bytes.fromhex("66b878563412 67668b848a00080000 faf4"))
        w.call("step", {"unit": "frames", "count": 1})
        rows = trace()
        after = rows[7:]
        ops = [r["opcode_bytes"] for r in after]
        assert ops.count("f3aa") == 4 and "cd30" in ops and "0f0b" in ops, ops
        assert ops[-4:] == ["66b878563412", "67668b848a00080000", "fa", "f4"], ops

        def cell(r, i):
            return struct.unpack_from("<I", bytes.fromhex(r["cells_le"]), i * 4)[0]

        assert [cell(r, 20) & 65535 for r in after if r["opcode_bytes"] == "f3aa"] == [
            3,
            2,
            1,
            0,
        ]
        assert [
            (r["pc"], cell(r, 141), cell(r, 142))
            for r in after
            if r["pc"] in (0x720, 0x730)
        ] == [(0x720, 0x30, 2), (0x730, 6, 1)]
        cross = next(r for r in after if r["pc"] == 0xFFE)
        assert (
            cross["physical_first"],
            cross["physical_last"],
            cross["operand_bits"],
        ) == (0xFFE, 0x1003, 32)
        assert (
            next(r for r in after if r["opcode_bytes"].startswith("6766"))[
                "address_bits"
            ]
            == 32
        )
        before = w.call("status")["scheduler_diagnostics"]
        ref = debug(
            "record_window",
            {
                "origin": "next_frame_boundary",
                "frames": 1,
                "event_classes": [
                    "frame_boundary",
                    "xbox_x86_instruction_block",
                    "xbox_x86_instruction_fence",
                    "frame_completed",
                ],
                "output_root": str(d),
            },
        )
        verdict = json.loads(
            subprocess.check_output(
                [
                    ROOT / "target/release/emucap",
                    "verify-instruction-trace",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ]
            )
        )
        end = w.call("status")["scheduler_diagnostics"]
        assert (
            verdict["instruction_records"] == 0
            and before["instructions"] == end["instructions"]
            and before["virtual_ns"] < end["virtual_ns"]
        )
        w.call("load_state", pre_edges)
        # Initialize master PIC vector 0x20, mask all but PIT IRQ0, and set a one-shot.
        write(0x20 * 4, struct.pack("<HH", 0x780, 0))
        write(0x780, bytes.fromhex("b020 e620 cf"))
        write(
            0x700,
            bytes.fromhex(
                "fa b011 e620 b020 e621 b004 e621 b001 e621 b0fe e621 "
                "b030 e643 b034 e640 b012 e640 fb f4 fa f4"
            ),
        )
        w.call("step", {"unit": "frames", "count": 2})
        irq_rows = trace()
        handler = [r for r in irq_rows if r["pc"] == 0x780]
        assert handler and all(
            cell(r, 141) == 0x20 and cell(r, 142) == 3 for r in handler
        )
        assert irq_rows[-1]["opcode_bytes"] == "f4"
        w.call("load_state", pre_edges)
        program = d / "fetch-fault.bin"
        subprocess.run(
            [
                "nasm",
                "-f",
                "bin",
                Path(__file__).with_name("dispatch_fetch_fault.asm"),
                "-o",
                program,
            ],
            check=True,
        )
        write(0x700, program.read_bytes())
        write(0x1000 + 14 * 8, struct.pack("<HHHH", 0x850, 8, 0x8E00, 0))
        write(0x850, bytes.fromhex("fa f4"))
        write(0x2000, struct.pack("<I", 0x3003))
        write(0x3000, struct.pack("<8I", *(0x1000 * i + 3 for i in range(7)), 0))
        write(0x6FFF, bytes.fromhex("66"))
        w.call("step", {"unit": "frames", "count": 1})
        fault_rows = trace()
        assert [r["pc"] for r in fault_rows[-2:]] == [0x850, 0x851], fault_rows[-2:]
        assert all(r["pc"] not in (0x6FFF, 0x7000) for r in fault_rows)
        assert cell(fault_rows[-2], 64) == 0x7000
        assert (cell(fault_rows[-2], 141), cell(fault_rows[-2], 142)) == (14, 1)
        (d / "result.json").write_text(
            json.dumps(
                {
                    "first": first,
                    "rows": after,
                    "idle": ref,
                    "irq_rows": irq_rows,
                    "fault_rows": fault_rows,
                    "before": before,
                    "end": end,
                },
                indent=2,
            )
        )
    finally:
        try:
            if launched:
                w.call("stop", {"launch_id": launched["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
