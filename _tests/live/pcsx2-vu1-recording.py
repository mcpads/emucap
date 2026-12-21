"""Independently compare VIF1 uploads, CMSAR1 starts and VU1 actual decoded words."""

import argparse
from collections import Counter
from importlib import import_module
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from pcsx2_vu0_negative import reject
from observation_speed import Witness, free_port
from instruction_block import decoded_rows
from pcsx2_vu0_guest import PAIRS, EE_RESULT, SENTINEL
from pcsx2_vu1_guest import MICRO_ENTRY, fixture

BLOCK = "ps2_vu1_micro_block"
FENCE = "ps2_vu1_micro_fence"


def verify_pairs(ref):
    events = import_module("pcsx2-ee-blocks").events
    calls = Counter()
    costs = Counter()
    last_program = None
    prior_work = None
    work = 0
    mismatches = 0
    for block in events(ref, BLOCK):
        for _, tick, state in decoded_rows(block, 203):
            c = struct.unpack("<203I", state)
            pc, upper, lower, role = c[:4]
            i = (pc - MICRO_ENTRY * 8) // 8
            assert 0 <= i < 9 and pc == 8 * (MICRO_ENTRY + i)
            raw_start, raw_end, program, base = struct.unpack_from("<4Q", state, 16)
            cause, start_pc = c[191:193]
            seq = lambda i: c[i] | (c[i + 1] << 32)
            start, lo, hi, head = map(seq, (193, 195, 198, 201))
            assert start_pc == 8 * MICRO_ENTRY and 0 < lo < hi < start <= head
            assert c[200] == upper == PAIRS[i][1]
            if i == 0:
                immediate = lower & 0x7FF
                assert (cause, immediate, c[197] & 0x7FF) in (
                    (1, 0x123, 0x123),
                    (1, 0x234, 0x234),
                    (2, 0x345, 0x234),
                )
                calls[(cause, immediate)] += 1
            else:
                assert c[197] == lower == PAIRS[i][0]
            assert role == (1 if i == 2 else 2 if i == 3 else 0)
            mismatches += c[197] != lower
            assert raw_start >= base and raw_end > raw_start
            if last_program is not None and i == 0:
                assert last_program + 1 == program
            last_program = program
            if prior_work is not None:
                assert prior_work == tick
            cost = raw_end - raw_start
            prior_work = tick + cost
            work += cost
            costs[(i, cost, seq(187), seq(189))] += 1
    assert set(calls) == {(1, 0x123), (1, 0x234), (2, 0x345)}
    assert mismatches == calls[(2, 0x345)]
    fences = list(events(ref, FENCE))
    assert (
        len(fences) == 2
        and work == fences[-1]["clock"]["tick"] - fences[0]["clock"]["tick"]
    )
    return dict(
        calls=[
            dict(source=src, immediate=imm, count=n)
            for (src, imm), n in sorted(calls.items())
        ],
        work=work,
        mismatches=mismatches,
        costs=[[i, c, u, l, n] for (i, c, u, l), n in sorted(costs.items())],
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "native", "output"):
        ap.add_argument("--" + k, type=Path, required=k != "native")
    a = ap.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    game = out / "vu1.elf"
    fixture(game)
    with tempfile.TemporaryDirectory(prefix="v1-", dir="/tmp") as home:
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_EMU_HOME=home,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_PCSX2_BIOS=str(a.bios),
        )
        if a.native:
            env.update(
                EMUCAP_PCSX2_BIN=str(a.native),
                EMUCAP_PCSX2_BRIDGE_BIN=str(a.bin / "emucap-pcsx2-bridge"),
            )
        w = Witness(out, env, binary=a.bin / "emucap-mcp")
        session = None
        try:
            w.process.initialize()
            session = w.call(
                "launch",
                dict(
                    system="ps2",
                    content_path=str(game),
                    display=False,
                    sound=False,
                    execution_profile="pcsx2_vu1_micro",
                ),
            )
            if w.call("status")["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})

            def ram():
                return struct.unpack(
                    "<11I",
                    bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(memory_type="ee", address=EE_RESULT, length=44),
                        )["hex"]
                    ),
                )

            for _ in range(10):
                w.call("step", dict(unit="frames", count=10))
                if ram()[3]:
                    break
            baseline = ram()
            assert (baseline[:3], baseline[4:7], baseline[8:]) == (
                (0x123, 0x124, SENTINEL),
                (0x234, 0x235, SENTINEL),
                (0x345, 0x346, SENTINEL),
            ), baseline
            ref = import_module("pcsx2-ee-marked").debug(
                w,
                "record_window",
                dict(
                    origin="next_frame_boundary",
                    frames=2,
                    event_classes=["frame_boundary", BLOCK, FENCE, "frame_completed"],
                    output_root=str(out),
                    limits={"max_host_ms": 120000},
                ),
            )
            receipt = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ]
                )
            )
            data = verify_pairs(ref)
            data["rejections"] = {
                field: reject(a.bin / "emucap", ref, field, "vu1")
                for field in ("clock", "future_upload")
            }
            data.update(
                ram=[baseline, ram()],
                server=w.call("status").get("server_build"),
                manifest=ref["manifest_sha256"],
                coverage=receipt["producer_coverage"],
                frames=[receipt["f_start"], receipt["f_end"]],
                pairs=receipt["instruction_records"],
            )
            (out / "proof.json").write_text(json.dumps(data, indent=2) + "\n")
        finally:
            try:
                if session:
                    w.call("stop", {"launch_id": session["launch_id"]})
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
