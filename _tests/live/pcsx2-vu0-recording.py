"""Verify actual decoded micro pairs, pipeline clocks and EE-observed VU0 guest writes."""

import argparse
import hashlib
from collections import Counter
from importlib import import_module
import json, os, struct, subprocess, tempfile
from pathlib import Path
from observation_speed import Witness, free_port
from instruction_block import decoded_rows
from pcsx2_vu0_negative import reject
from pcsx2_vu0_guest import EE_RESULT, SENTINEL, PAIRS, fixture

BLOCK = "ps2_vu0_micro_block"
FENCE = "ps2_vu0_micro_fence"


def normalized(ref, frame):
    rows = [
        (tick, state)
        for event in import_module("pcsx2-ee-blocks").events(ref, BLOCK)
        if event["frame"] == frame
        for _, tick, state in decoded_rows(event, 191)
    ]
    assert rows
    digest = hashlib.sha256()
    first_program = int.from_bytes(rows[0][1][32:40], "little")
    for tick, state in rows:
        program = int.from_bytes(state[32:40], "little")
        digest.update(
            struct.pack("<Q", tick - rows[0][0])
            + state[:32]
            + struct.pack("<Q", program - first_program)
            + state[40:]
        )
    return dict(rows=len(rows), sha256=digest.hexdigest())


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "output"):
        ap.add_argument("--" + k, type=Path, required=True)
    ap.add_argument("--native", type=Path)
    a = ap.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    game = out / "vu0.elf"
    fixture(game)
    with tempfile.TemporaryDirectory(prefix="vu-", dir="/tmp") as home:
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
                    execution_profile="pcsx2_vu0_micro",
                ),
            )
            if w.call("status")["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})

            def ram():
                return struct.unpack(
                    "<4I",
                    bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(address=EE_RESULT, length=16, memory_type="ee"),
                        )["hex"]
                    ),
                )

            for _ in range(6):
                w.call("step", dict(unit="frames", count=10))
                if ram()[3]:
                    break
            start = ram()
            macro = w.call(
                "read_memory", dict(memory_type="ee", address=EE_RESULT + 16, length=4)
            )
            assert int.from_bytes(bytes.fromhex(macro["hex"]), "little") == 0x34, macro
            assert start[:3] == (0x123, 0x124, SENTINEL), start
            saved = out / "vu0.p2s"
            w.call("save_state", dict(path=str(saved)))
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
            proof = json.loads(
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
            end = ram()
            hits = Counter()
            roles = Counter()
            costs = Counter()
            programs = set()
            calls = 0
            lower_stall = upper_stall = work = 0
            all_events = import_module("pcsx2-ee-blocks").events
            for event in all_events(ref, BLOCK):
                for ordinal, tick, state in decoded_rows(event, 191):
                    c = struct.unpack("<191I", state)
                    pc, upper, lower, role = c[:4]
                    assert (
                        pc % 8 == 0
                        and (lower, upper) == PAIRS[pc // 8]
                        and pc // 8 < len(PAIRS) - 1
                    ), c[:8]
                    raw_start, raw_end, program, base = struct.unpack_from(
                        "<4Q", state, 4 * 4
                    )
                    us, ls = struct.unpack_from("<2Q", state, 187 * 4)
                    assert raw_end > raw_start >= base and program
                    upper_stall += us
                    lower_stall += ls
                    delta = raw_end - raw_start
                    work += delta
                    costs[(pc, delta, us, ls)] += 1
                    roles[role] += 1
                    hits[pc] += 1
                    programs.add(program)
                    assert c[146 + 3] == 0x34, c[146:151]
                    if pc == 0:
                        calls += 1
                    if pc == 16:
                        assert role == 1
                    if pc == 24:
                        assert role == 2
                    if pc == 32:
                        assert us > 0
                    if pc == 48:
                        assert ls > 0
            fences = list(all_events(ref, FENCE))
            assert (
                len(fences) == 2
                and work == fences[1]["clock"]["tick"] - fences[0]["clock"]["tick"]
            )
            assert end[3] - start[3] in range(calls - 1, calls + 2) and all(
                roles[i] for i in (0, 1, 2)
            )
            assert (
                upper_stall
                and lower_stall
                and proof["producer_coverage"]["cpu"] == "vu0"
            )
            data = dict(
                server=w.call("status").get("server_build"),
                manifest=ref["manifest_sha256"],
                rows=proof["instruction_records"],
                coverage=proof["producer_coverage"],
                frame=[proof["f_start"], proof["f_end"]],
                work=work,
                upper_stall=upper_stall,
                lower_stall=lower_stall,
                calls=calls,
                programs=len(programs),
                roles=roles,
                costs=[
                    dict(pc=pc, cycles=dt, upper=us, lower=ls, count=n)
                    for (pc, dt, us, ls), n in sorted(costs.items())
                ],
                ram=[start, end],
                rejections={
                    k: reject(a.bin / "emucap", ref, k) for k in ("clock", "lower_role")
                },
            )
            w.call("load_state", dict(path=str(saved)))
            w.call("step", dict(unit="frames", count=1))
            restored = import_module("pcsx2-ee-marked").debug(
                w,
                "record_window",
                dict(
                    origin="next_frame_boundary",
                    frames=1,
                    output_root=str(out),
                    event_classes=["frame_boundary", BLOCK, FENCE, "frame_completed"],
                    limits={"max_host_ms": 120000},
                ),
            )
            rp = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        restored["bundle_path"],
                        "--manifest-sha256",
                        restored["manifest_sha256"],
                    ]
                )
            )
            original = normalized(ref, proof["f_end"] - 1)
            replay = normalized(restored, rp["f_start"])
            data["restore"] = dict(
                original=original,
                restored=replay,
                original_epoch=proof["producer_coverage"]["clock_epoch"],
                new_epoch=rp["producer_coverage"]["clock_epoch"],
            )
            (out / "restore-comparison.json").write_text(
                json.dumps(data["restore"], indent=2)
            )
            assert data["restore"]["new_epoch"] > data["restore"]["original_epoch"]
            assert replay == original, data["restore"]
            (out / "proof.json").write_text(json.dumps(data, indent=2) + "\n")
        finally:
            try:
                if session:
                    w.call("stop", dict(launch_id=session["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
