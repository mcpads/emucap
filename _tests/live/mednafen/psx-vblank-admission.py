"""Qualify GPU VBlank admission through PSX I_STAT/I_MASK, R3000A IP2, and the guest handler."""

import argparse
import importlib
import json
from pathlib import Path
import struct

from dispatch_window import dispatch_window
from host_identity import host_environment, verify_bundle_host, verify_launch

cop = importlib.import_module("psx-cop0-transitions")
SAMPLE = 0x1000
MMIO = 0xBF801070
IP2 = 1 << 10
BEV = 1 << 22


def fixture(folder):
    exe, firmware, _ = importlib.import_module("psx-instruction-recording").fixture(
        folder
    )
    bios = bytearray(512 * 1024)

    def put(off, words):
        struct.pack_into("<" + "I" * len(words), bios, off, *words)

    put(0, [0x08000000 | ((cop.BASE + 0x400) >> 2 & 0x3FFFFFF), 0])
    sw = cop.sw

    def lw(r, b, off=0):
        return 0x8C000000 | b << 21 | r << 16 | off

    def phase(code):
        return [0x24080000 | code, sw(8, 16, 4)]

    def sample(off):
        return [
            lw(8, 17),
            lw(9, 17, 4),
            cop.mf(10, 13),
            cop.mf(11, 12),
            cop.mf(12, 14),
            0,
        ] + [sw(8 + i, 16, off + 4 * i) for i in range(5)]

    # The handler logs status, mask, cause, SR, EPC before acknowledging the source.
    # Then it disables the IRQ controller mask, acknowledges I_STAT and resumes through JR EPC/RFE.
    handler = sample(0x60) + [sw(0, 17, 4), sw(0, 17, 0), cop.jr(12), cop.RFE]
    put(0x180, handler)
    main = (
        cop.imm(16, 0xA0000000 + SAMPLE)
        + cop.imm(17, MMIO)
        + cop.imm(1, 13)
        + cop.imm(2, 7)
    )
    main += [sw(0, 17, 4), sw(0, 17, 0)]
    main += cop.imm(8, BEV | IP2 | 1) + [cop.mt(8, 12)]

    def delay():
        return [0x0022001B, 0x00001812] * 8

    def wait_command(word):
        start = len(main)
        main.extend(delay() + [lw(8, 16, 0), 0, 0x24090000 | word])
        main.extend([0x15090000 | ((start - len(main) - 1) & 65535), 0])

    # Wait for a GPU VBlank edge after clearing the power-on status.
    start = len(main)
    main += delay() + [lw(8, 17), 0, 0x31080001]
    main += [0x11000000 | ((start - len(main) - 1) & 65535), 0]
    main += sample(0x20) + phase(1)
    wait_command(1)
    main += (
        cop.imm(8, BEV | IP2)
        + [cop.mt(8, 12), 0x24080001, sw(8, 17, 4)]
        + sample(0x40)
        + phase(2)
    )
    wait_command(2)
    main += cop.imm(8, BEV | IP2 | 1) + [cop.mt(8, 12)]
    site = cop.BASE + 0x400 + len(main) * 4
    sentinel = 0x24150055
    main += [sentinel, sw(21, 16, 8)] + sample(0x80) + phase(3)
    idle = len(main)
    main += delay()
    main += [0x10000000 | ((idle - len(main) - 1) & 65535), 0]
    put(0x400, main)
    for f in firmware.glob("*.bin"):
        f.write_bytes(bios)
    return exe, firmware, site, sentinel


def run(args, record=dispatch_window):
    folder = args.output
    folder.mkdir(parents=True)
    exe, firmware, site, sentinel = fixture(folder)
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(cop.ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(firmware),
        EMUCAP_PORT=str(cop.free_port()),
    )
    w = cop.Witness(folder, env, args.bin / "emucap-mcp")
    launch = None

    def words(off, count):
        dat = bytes.fromhex(
            w.call(
                "read_memory",
                dict(memory_type="ram", address=SAMPLE + off, length=count * 4),
            )["hex"]
        )
        return list(struct.unpack("<" + "I" * count, dat))

    def command(value):
        w.call(
            "write_memory",
            dict(memory_type="ram", address=SAMPLE, hex=struct.pack("<I", value).hex()),
        )

    def stage(phase):
        assert words(4, 1) == [phase]
        return words(phase * 0x20, 5)

    try:
        w.process.initialize()
        launch = w.launch_frozen("psx", exe)
        verify_launch(launch, args.binary)
        w.call("step", dict(unit="frames", count=2))
        first = stage(1)
        assert (
            first[0] & 1
            and not first[1] & 0x7FF
            and not first[2] & IP2
            and first[3] == BEV | IP2 | 1
        )
        assert cop.history(w)["count"] == 0
        command(1)
        w.call("step", dict(unit="frames", count=1))
        second = stage(2)
        assert (
            (second[0] & second[1] & 0x7FF) == 1
            and second[2] & IP2
            and second[3] == BEV | IP2
        )
        assert cop.history(w)["count"] == 0
        save = folder / "pending.mcs"
        w.call("save_state", dict(path=str(save)))
        command(2)
        proof, _, _, ops = record(
            w.call,
            args.bin / "emucap",
            folder,
            w.call("status"),
            "next_frame_boundary",
            "psx",
            100000,
        )
        verify_bundle_host(folder / proof["capture_id"], launch)
        log = stage(3)
        after = words(0x80, 5)
        assert (
            words(8, 1) == [0x55]
            and log[0] & log[1] & 0x7FF == 1
            and not log[2] & 0x300
            and log[2] & IP2
        )
        # I_STAT may latch another VBlank on later frames; guest took this sample
        # immediately after acknowledge and before a new edge.
        assert not after[0] & 1 and not after[1] & 0x7FF and not after[2] & IP2
        h = cop.history(w)
        irq, rfe = h["events"]
        assert h["count"] == 2 and [irq["kind"], rfe["kind"]] == ["interrupt", "rfe"]
        assert (
            irq["cpu_ordinal"] is None
            and irq["opcode"] == sentinel
            and irq["code"] == 0
        )
        assert irq["pc"] == irq["epc"] == log[4] == site and irq["branch_delay"] == 0
        assert (
            irq["sr_before"] == BEV | IP2 | 1
            and [irq["cause"], irq["sr_after"]] == log[2:4]
        )
        targets = {e["payload"]["ordinal"]: e for e in ops}
        assert (
            targets[irq["next_cpu_ordinal"]]["payload"]["pc"]
            == irq["handler"]
            == cop.BASE + 0x180
        )
        assert (
            rfe["next_pc"] == site
            and rfe["sr_after"] == irq["sr_before"]
            and rfe["branch_delay"] == 3
        )
        assert targets[rfe["next_cpu_ordinal"]]["payload"]["pc"] == site
        assert [e["payload"]["ordinal"] for e in ops if e["payload"]["pc"] == site] == [
            rfe["next_cpu_ordinal"]
        ]
        w.call("load_state", dict(path=str(save)))
        basis = cop.history(w)
        assert basis["count"] == 0 and basis["epoch"] != h["epoch"]
        assert stage(2) == second
        command(2)
        w.call("step", dict(unit="frames", count=1))
        restored = cop.history(w)
        assert stage(3) == log and words(0x80, 5) == after
        # Frame-origin dispatch fence provides the independent basis after load.
        cpu_base = ops[0]["payload"]["ordinal"]
        bundle = next(folder.glob("capture-*/events/segment-000.ndjson"))
        with bundle.open() as events:
            fence = next(
                json.loads(line)
                for line in events
                if '"class":"psx_instruction_fence"' in line
            )
        assert (
            not fence["payload"]["closing"] and fence["payload"]["ordinal"] == cpu_base
        )

        def rebase(e):
            r = dict(e)
            for k in ("next_cpu_ordinal", "cpu_ordinal"):
                if r[k] is not None:
                    r[k] -= cpu_base
            for k in ("tick", "fetch_tick"):
                r[k] -= fence["clock"]["tick"]
            return r

        assert [rebase(e) for e in h["events"]] == restored["events"]
        (folder / "result.json").write_text(
            json.dumps(
                dict(
                    host=launch["host_build"],
                    instructions=proof["instruction_records"],
                    i_mask_blocked=first,
                    ie_blocked=second,
                    handler_log=log,
                    after_ack=after,
                    transitions=h,
                    restored=restored,
                ),
                indent=2,
            )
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
    run(p.parse_args())
