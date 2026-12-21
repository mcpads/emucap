"""Compare completed HuC6280 RTI pops with generated code, guest stack copies and dispatch."""

import argparse
import json
from pathlib import Path
import runpy
import sys

from dispatch_window import dispatch_window
from host_identity import host_environment, verify_launch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

IRQ = runpy.run_path(str(HERE / "pce-accepted-irqs.py"))


def cartridge(path, speed, dense, *, reload=None):
    IRQ["cartridge"](path, (0 if dense else 31) if reload is None else reload, speed)
    rom = bytearray(path.read_bytes())
    # Synthetic frame returning to E000: S crosses 00 while pushing E0,00,15.
    stub = bytes.fromhex("78") + bytes([0xD4 if speed else 0x54])
    stub += bytes.fromhex("a9f8 5302 a201 9a a9e0 48 a900 48 a915 48 40")
    rom[0x300 : 0x300 + len(stub)] = stub
    rom[0x1FFE:0x2000] = b"\x00\xe3"
    handlers = {}
    for start in (0xE100, 0xE140, 0xE180):
        offset = rom.index(0x40, (start & 0x1FFF) + 22, (start & 0x1FFF) + 0x40)
        if start == 0xE140:
            # Nested BRK from within the hardware IRQ1 handler. The interrupt
            # disable flag stays set and the BRK uses the IRQ2 software vector.
            rom[offset : offset + 3] = bytes.fromhex("00 ea 40")
            offset += 2
        handlers[start] = 0xE000 + offset
    path.write_bytes(rom)
    return 0xE300 + len(stub) - 1, handlers


def history(w):
    h = w.call("get_state")["pce_rti_returns"]
    assert h["format"] == "huc6280_rti_returns_v1" and h["valid"] and h["epoch"] > 0
    assert h["domain"] == "pce.master_clock" and h["capacity"] == 16
    assert h["first_retained"] == max(0, h["completed"] - h["capacity"])
    assert [r["index"] for r in h["events"]] == list(
        range(h["first_retained"], h["completed"])
    )
    return h


def verify(args, folder, speed, dense):
    folder.mkdir()
    rom = folder / "guest.pce"
    synthetic, handlers = cartridge(rom, speed, dense)
    w = Witness(
        folder,
        host_environment(
            args.binary,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)
        assert history(w)["completed"] == 0
        proof, _, _, opcodes = dispatch_window(
            w.call,
            args.bin / "emucap",
            folder,
            w.call("status"),
            "reset_release",
            "pce",
            100000,
        )
        current = history(w)
        entry = IRQ["history"](w)
        counts = list(IRQ["ram"](w, 0, 3))
        ops = {r["payload"]["ordinal"]: r for r in opcodes}
        returns = [r for r in opcodes if r["payload"]["opcode"] == 0x40]
        assert current["completed"] == len(returns) == 1 + sum(counts)
        assert entry["accepted"] == sum(counts[:2]) and counts[2] == 1 + counts[1]
        assert (current["first_retained"] > 0) == dense
        for e in current["events"]:
            before = ops[e["cpu_ordinal"]]
            after = ops[e["cpu_ordinal"] + 1]
            a, b = before["payload"], after["payload"]
            assert (a["pc"], a["opcode"], a["s"], a["p"], a["mpr1"]) == (
                e["pc"],
                0x40,
                e["sp"],
                e["p"],
                e["stack_mpr"],
            )
            assert before["clock"]["tick"] == e["start_tick"]
            assert (
                after["clock"]["tick"]
                == e["end_tick"]
                == e["start_tick"] + (21 if speed else 84)
            )
            assert (b["pc"], b["p"], b["s"]) == (
                e["restored_pc"],
                e["restored_p"],
                e["restored_sp"],
            )
            assert e["restored_pc"] == e["popped_lo"] | e["popped_hi"] << 8
            assert (
                e["restored_p"] == e["popped_p"]
                and e["restored_sp"] == (e["sp"] + 3) % 256
            )
            assert e["stack_mpr"] == 0xF8 and e["speed"] == speed
        rows = current["events"]
        if not dense:
            first = rows[0]
            assert (
                first["pc"],
                first["restored_pc"],
                first["restored_p"],
                first["restored_sp"],
            ) == (synthetic, 0xE000, 0x15, 1)
            for handler, address in ((0xE100, 0x40), (0xE140, 0x44), (0xE180, 0x48)):
                e = next(e for e in reversed(rows) if e["pc"] == handlers[handler])
                assert IRQ["ram"](w, address, 3) == bytes(
                    [e["popped_p"], e["popped_lo"], e["popped_hi"]]
                )
            nested = next(
                e
                for e in rows
                if e["pc"] == handlers[0xE180] and e["restored_pc"] == handlers[0xE140]
            )
            assert rows[nested["index"] + 1]["pc"] == handlers[0xE140]
        save = folder / "resume.mcs"
        w.call("save_state", dict(path=str(save)))
        w.call("step", dict(unit="frames", count=1))
        following = history(w)
        w.call("load_state", dict(path=str(save)))
        basis = history(w)
        assert (
            basis["completed"] == 0
            and not basis["events"]
            and basis["epoch"] != following["epoch"]
        )
        w.call("step", dict(unit="frames", count=1))
        restored = history(w)
        assert restored["completed"] == following["completed"] - current["completed"]

        def facts(e):
            return {k: v for k, v in e.items() if k not in ("index", "cpu_ordinal")}

        assert [
            facts(e) for e in following["events"] if e["index"] >= current["completed"]
        ] == [facts(e) for e in restored["events"]]
        result = dict(
            host=launch["host_build"],
            instructions=proof["instruction_records"],
            counts=counts,
            irq_accepted=entry["accepted"],
            rti=current,
            restored=restored,
        )
        (folder / "result.json").write_text(json.dumps(result, indent=2))
        print(speed, dense, counts, current["completed"], flush=True)
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    for speed, dense, name in (
        (1, False, "fast"),
        (0, False, "slow"),
        (1, True, "ring"),
    ):
        verify(args, args.output / name, speed, dense)
