"""Observe native exception admission and the independent RFE status pop with a generated PSX BIOS."""

import argparse
import importlib
import json
from pathlib import Path
import struct
import sys
from dispatch_window import dispatch_window
from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

BASE = 0xBFC00000
RFE = 0x42000010


def imm(r, v):
    return [
        0x3C000000 | r << 16 | (v >> 16),
        0x34000000 | r << 21 | r << 16 | (v & 65535),
    ]


def mt(r, d):
    return 0x40800000 | r << 16 | d << 11


def mf(r, d):
    return 0x40000000 | r << 16 | d << 11


def jr(r):
    return r << 21 | 8


def sw(r, b, off):
    return 0xAC000000 | b << 21 | r << 16 | off


def fixture(out, dense):
    exe, firmware, _ = importlib.import_module("psx-instruction-recording").fixture(out)
    bios = bytearray(512 * 1024)

    def put(off, words):
        struct.pack_into("<" + "I" * len(words), bios, off, *words)

    put(0, [0x08000000 | ((BASE + 0x400) >> 2 & 0x3FFFFFF), 0])
    # The guest logs independently read COP0 CAUSE/EPC/SR/TAR/BadVAddr before acknowledging software INT.
    handler = [mf(10, 13), mf(11, 14), mf(12, 12), mf(13, 6), mf(14, 8), 0]
    handler += [sw(10 + i, 17, 4 * i) for i in range(5)]
    handler += [0x26310014, mt(0, 13), jr(25), RFE]
    put(0x180, handler)
    main = imm(17, 0xA0001000) + imm(8, 0x400001) + [mt(8, 12)]

    def pc():
        return BASE + 0x400 + len(main) * 4

    def test(words):
        resume = pc() + (2 + len(words)) * 4
        main.extend(imm(25, resume) + words)

    # Taken/untaken delay-slot traps have different BDBT. Unaligned fetch never dispatches.
    test([0xC])
    test([0x10000003, 0xD, 0, 0])
    test([0x14000001, 0xC])
    main += imm(8, 0x7FFFFFFF)
    test([0x21090001])
    main += imm(8, 0xA0000001)
    test([0x8D090000])
    test([sw(9, 8, 0)])
    main += imm(8, BASE + 3)
    test([jr(8), 0])
    # Write a guest low-vector trampoline before clearing BEV.
    main += imm(16, 0xA0000080)
    for i, w in enumerate(imm(26, BASE + 0x180) + [jr(26), 0]):
        main += imm(8, w) + [sw(8, 16, 4 * i)]
    main += imm(8, 0x101) + [mt(8, 12)] + imm(8, 0x100)
    test(
        [mt(8, 13), 0x24150077]
    )  # displaced ADDIU must not reach a dispatch or write GPR21
    main += [
        sw(21, 16, 0x80),
        RFE,
    ]  # standalone RFE has no control-transfer association
    main += imm(1, 13) + imm(2, 7)
    period = 30 if dense else 900
    repeat = pc()
    main += (
        [0x24090000 | period] + [0x0022001B, 0x00001812] * 8 + [0x1520FFEF, 0x2529FFFF]
    )
    test([0xC])
    main += [0x08000000 | (repeat >> 2 & 0x3FFFFFF), 0]
    put(0x400, main)
    for path in firmware.glob("*.bin"):
        path.write_bytes(bios)
    return exe, firmware


def history(w):
    h = w.call("get_state")["psx_exception_transitions"]
    assert (
        h["format"] == "psx_cop0_transitions_v1"
        and h["domain"] == "psx.cpu_clock"
        and h["valid"]
        and h["epoch"] > 0
    )
    assert h["capacity"] == 32 and h["first_retained"] == max(0, h["count"] - 32)
    assert [e["index"] for e in h["events"]] == list(
        range(h["first_retained"], h["count"])
    )
    return h


def run(args, folder, dense):
    folder.mkdir()
    exe, firmware = fixture(folder, dense)
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_MEDNAFEN_FIRMWARE=str(firmware),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("psx", exe)
        verify_launch(launch, args.binary)
        assert history(w)["count"] == 0
        proof, fences, _, ops = dispatch_window(
            w.call,
            args.bin / "emucap",
            folder,
            w.call("status"),
            "reset_release",
            "psx",
            100000,
        )
        verify_bundle_host(folder / proof["capture_id"], launch)
        h = history(w)
        rows = h["events"]
        assert (h["first_retained"] > 0) == dense
        by = {r["payload"]["ordinal"]: r for r in ops}
        for e in rows:
            k = e["kind"]
            own = e["cpu_ordinal"]
            if own is not None:
                r = by[own]
                p = r["payload"]
                assert (
                    e["next_cpu_ordinal"] == own + 1
                    and p["pc"] == e["pc"]
                    and p["opcode"] == e["opcode"]
                )
                assert (
                    r["clock"]["tick"] == e["fetch_tick"] <= e["tick"]
                    and p["sr"] == e["sr_before"]
                )
                assert (
                    p["next_pc"] == e["next_pc"]
                    and p["branch_delay"] == e["branch_delay"]
                )
            nxt = by[e["next_cpu_ordinal"]]
            assert nxt["clock"]["tick"] >= e["tick"]
            if k == "rfe":
                assert e["opcode"] == RFE and e["handler"] is None and e["code"] is None
                assert e["sr_after"] == (e["sr_before"] & ~15) | (
                    (e["sr_before"] >> 2) & 15
                )
                assert nxt["payload"]["pc"] == e["next_pc"]
            else:
                assert (
                    nxt["payload"]["pc"]
                    == e["handler"]
                    == (0xBFC00180 if e["sr_before"] & (1 << 22) else 0x80000080)
                )
                assert e["epc"] == (e["pc"] - 4 if e["branch_delay"] & 2 else e["pc"])
                assert (
                    e["cause"] >> 30 == e["branch_delay"]
                    and (e["cause"] >> 2) & 31 == e["code"]
                )
                assert e["sr_after"] == (e["sr_before"] & ~63) | (
                    (e["sr_before"] << 2) & 63
                )
                if e["branch_delay"] & 2:
                    assert e["tar"] == e["next_pc"]
                assert (
                    nxt["payload"]["epc"] == e["epc"]
                    and nxt["payload"]["cause"] == e["cause"]
                )
            assert nxt["payload"]["sr"] == e["sr_after"]
        if not dense:
            exceptions = [e for e in rows if e["kind"] != "rfe"]
            assert [e["code"] for e in exceptions[:8]] == [8, 9, 8, 12, 4, 5, 4, 0]
            assert [e["branch_delay"] for e in exceptions[:3]] == [0, 3, 2]
            assert (
                exceptions[6]["kind"] == "fetch_address_error"
                and exceptions[6]["bad_address"] == BASE + 3
            )
            assert all(
                exceptions[6][k] is None
                for k in ("opcode", "fetch_tick", "cpu_ordinal")
            )
            assert (
                exceptions[7]["kind"] == "interrupt"
                and exceptions[7]["cpu_ordinal"] is None
                and exceptions[7]["opcode"] == 0x24150077
            )
            assert all(e["payload"]["opcode"] != 0x24150077 for e in ops)
            assert (
                w.call("read_memory", dict(memory_type="cpu", address=0x100, length=4))[
                    "hex"
                ]
                == "00000000"
            )
            assert {e["branch_delay"] for e in rows if e["kind"] == "rfe"} == {0, 3}
            data = bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(
                        memory_type="cpu", address=0x1000, length=len(exceptions) * 20
                    ),
                )["hex"]
            )
            for i, e in enumerate(exceptions):
                assert struct.unpack_from("<5I", data, i * 20) == tuple(
                    e[k] for k in ("cause", "epc", "sr_after", "tar", "bad_address")
                )
        save = folder / "resume.mcs"
        w.call("save_state", dict(path=str(save)))
        w.call("step", dict(unit="frames", count=1))
        after = history(w)
        w.call("load_state", dict(path=str(save)))
        loaded = history(w)
        assert loaded["epoch"] != after["epoch"] and loaded["count"] == 0
        w.call("step", dict(unit="frames", count=1))
        replay = history(w)
        assert replay["count"] == after["count"] - h["count"] and replay["count"] > 0

        # The dispatch clock and ordinal both restart at zero on a loaded state.
        # Use the independent pre-save frame fence, including the skipped prefix of a full ring.
        saved_tick = fences[-1]["clock"]["tick"]
        saved_ordinal = fences[-1]["payload"]["ordinal"]

        def after_save(e):
            r = dict(e)
            r["index"] -= h["count"]
            for k in ("cpu_ordinal", "next_cpu_ordinal"):
                if r[k] is not None:
                    r[k] -= saved_ordinal
            for k in ("fetch_tick", "tick"):
                if r[k] is not None:
                    r[k] -= saved_tick
            return r

        assert [
            after_save(e) for e in after["events"] if e["index"] >= h["count"]
        ] == replay["events"]
        (folder / "result.json").write_text(
            json.dumps(
                dict(
                    host=launch["host_build"],
                    instructions=proof["instruction_records"],
                    initial=h,
                    restored=replay,
                ),
                indent=2,
            )
        )
        print(
            folder.name,
            proof["instruction_records"],
            h["count"],
            replay["count"],
            flush=True,
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output.mkdir(parents=True)
    for dense in (False, True):
        run(args, args.output / ("dense" if dense else "normal"), dense)
