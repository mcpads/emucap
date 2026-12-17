"""Check the Z80 direct FM port at the native YM2612 consumer and its owning dispatch."""

import argparse
import json
import runpy
import struct
import subprocess
from pathlib import Path

from host_identity import host_environment, verify_bundle_host, verify_launch

BASE = runpy.run_path(str(Path(__file__).with_name("md-z80-recording.py")))
ROOT = BASE["ROOT"]
CPU = "md_scheduler_instruction"
FENCE = "md_scheduler_instruction_fence"


def fixture(path, dense):
    BASE["cartridge"](path, "reset")
    rom = bytearray(path.read_bytes())
    code = bytearray()
    program = bytearray()
    expected = []

    def word(address, val):
        code.extend(struct.pack(">HHI", 0x33FC, val, address))

    def store(addr, data, latch, kind, stored):
        program.extend([0x3E, data])
        pc = len(program)
        program.extend([0x32, addr & 255, addr >> 8])
        expected.append((pc, addr, data, latch, kind, stored))

    # At power on the 68000 owns neither the Z80 program nor an FM write in this history.
    word(0xA11100, 0x100)
    word(0xA11200, 0x100)
    # The 68000 sets bank 0 DAC data while the Z80 is held; the first sound
    # CPU data write consumes that existing latch, with no synthetic Z80 address row.
    code.extend(struct.pack(">HHI", 0x13FC, 0x2A, 0xA04000))
    store(0x4001, 0x80, 0x2A, "data", 0x80)
    store(0x5FFE, 0xB4, 0x1B4, "address_latch", None)
    program.extend(
        bytes.fromhex("06 20 10 fe")
    )  # DJNZ self: at least one FM sample elapses
    store(0x4001, 0xC0, 0x1B4, "data", 0xC0)  # data port 1 uses the latched bank 1
    store(0x4002, 0x28, 0x128, "address_latch", None)
    store(
        0x5FFF, 0x7F, 0x128, "data", None
    )  # Ym2612_Impl::write1 ignores regs below 0x30
    store(0x4000, 0x2B, 0x2B, "address_latch", None)
    store(0x4003, 0x80, 0x2B, "data", 0x80)
    if dense:
        program.extend(bytes.fromhex("06 48"))
        store(0x4001, 0x81, 0x2B, "data", 0x81)
        program.extend(
            bytes.fromhex("10 f9")
        )  # execute the LD A + LD (nn),A pair 72 times
        expected.extend([expected[-1]] * 71)
    program.extend(bytes.fromhex("f3 76"))
    for i, byte in enumerate(program):
        code.extend(struct.pack(">HHI", 0x13FC, byte, 0xA00000 + i))
    word(0xA11100, 0)
    code.extend(bytes.fromhex("4e72 2700 60fa"))
    rom[0x400 : 0x400 + len(code)] = code
    struct.pack_into(
        ">H",
        rom,
        0x18E,
        sum(v[0] for v in struct.iter_unpack(">H", rom[0x200:])) & 65535,
    )
    path.write_bytes(rom)
    return expected


def run(args, directory, dense=False, retail=None):
    directory.mkdir()
    rom = retail or directory / "program.md"
    expected = [] if retail else fixture(rom, dense)
    captures = directory / "captures"
    captures.mkdir()
    w = BASE["Witness"](
        directory,
        host_environment(
            args.binary,
            EMUCAP_EMU_HOME=str(directory / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_PORT=str(BASE["free_port"]()),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()

        def start():
            started = w.call(
                "launch",
                dict(
                    system="md",
                    content_path=str(rom),
                    start_frozen=True,
                    display=False,
                    sound=False,
                ),
            )
            verify_launch(started, args.binary)
            return started

        launch = start()

        def history():
            return w.call("get_state")["md_z80_ym2612"]

        initial = history()
        assert initial["valid"] and initial["count"] == 0
        warm = 0
        if retail:
            for _ in range(600):
                w.call("step", dict(unit="frames", count=1))
                if history()["count"]:
                    break
                warm += 1
            assert history()["count"], "No direct Z80 FM write in 600 retail frames"
            w.call("stop", dict(launch_id=launch["launch_id"]))
            launch = None
            launch = start()
            if warm:
                w.call("step", dict(unit="frames", count=warm))
            initial = history()
        before = history()["count"]
        status = w.call("status")
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=1,
                    output_root=str(captures),
                    event_classes=["frame_boundary", CPU, FENCE, "frame_completed"],
                ),
            ),
        )
        bundle = Path(ref["bundle_path"])
        verify_bundle_host(bundle, launch)
        checked = json.loads(
            subprocess.check_output(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ]
            )
        )
        owners = {}
        for seg in (bundle / "events").glob("*.ndjson"):
            for line in seg.open():
                e = json.loads(line)
                p = e["payload"]
                if e["class"] == CPU and p["cpu_id"] == 1:
                    owners[p["ordinal"]] = (
                        p["local_ordinal"],
                        p["cpu_tick"],
                        p["pc"],
                        p["opcode"],
                    )
        h = history()
        assert h == history() and h["valid"] and h["epoch"] == initial["epoch"]
        if retail:
            writes = [row for row in h["events"] if row["ordinal"] >= before]
            assert writes, (
                "Retail repeat launch had no FM writes in the observed window"
            )
            for row in writes:
                z = row["z80"]
                assert z and owners[z["scheduler_ordinal"]] == (
                    z["ordinal"],
                    z["tick"],
                    z["pc"],
                    z["opcode"],
                )
                assert row["stored"] is None or row["stored"] == row["data"]
            return dict(
                host=launch["host_build"],
                dispatches=checked["instruction_records"],
                warm_frames=warm,
                count_before=before,
                count=h["count"],
                first_retained=h["first_retained"],
                joined=len(writes),
                observed=h["events"][:8],
                joined_examples=writes[:8],
            )
        first = max(0, len(expected) - 64)
        assert (h["count"], h["capacity"], h["first_retained"]) == (
            len(expected),
            64,
            first,
        ), h
        previous = -1
        for i, (row, wanted) in enumerate(
            zip(h["events"], expected[first:], strict=True), first
        ):
            z = row["z80"]
            assert (
                z["pc"],
                row["address"],
                row["data"],
                row["latch"],
                row["kind"],
                row["stored"],
            ) == wanted, row
            assert row["ordinal"] == i and row["master_tick"] >= previous
            previous = row["master_tick"]
            assert owners[z["scheduler_ordinal"]] == (
                z["ordinal"],
                z["tick"],
                z["pc"],
                0x32,
            )
            if row["kind"] == "data":
                assert 0 < row["next_sample_in"] <= 1008
            else:
                assert row["next_sample_in"] is None and row["samples_run"] == 0
        if not dense:
            assert h["events"][2]["samples_run"] > 0
        save = directory / "halted.state"
        w.call("save_state", dict(path=str(save)))
        w.call("load_state", dict(path=str(save)))
        restored = history()
        assert (
            restored["epoch"] != h["epoch"]
            and restored["count"] == 0
            and restored["events"] == []
        )
        return dict(
            host=launch["host_build"],
            dispatches=checked["instruction_records"],
            count=h["count"],
            first_retained=first,
            examples=h["events"][:7],
            restored_count=restored["count"],
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", required=True, type=Path)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--retail", type=Path)
    a = p.parse_args()
    a.output.mkdir()
    for dense in (False, True):
        case = "rollover" if dense else "sparse"
        result = run(a, a.output / case, dense)
        (a.output / (case + ".json")).write_text(json.dumps(result, indent=2) + "\n")
    if a.retail:
        result = run(a, a.output / "retail", retail=a.retail.resolve(strict=True))
        (a.output / "retail.json").write_text(json.dumps(result, indent=2) + "\n")
