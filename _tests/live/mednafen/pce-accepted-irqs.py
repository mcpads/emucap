"""Cross-check the frozen HuCard IRQ observation against actual CPU dispatch and guest stack reads."""

import argparse
import json
import sys
from pathlib import Path

from dispatch_window import dispatch_window
from host_identity import host_environment, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port


def cartridge(path, reload, speed):
    rom = bytearray(32768)

    def put(pc, data):
        rom[pc & 0x1FFF : (pc & 0x1FFF) + len(data)] = data

    # Keep interrupts masked while mapping I/O and stack RAM. BRK shares the
    # IRQ2 vector, but must never appear as an accepted hardware IRQ.
    main = bytes.fromhex("78 d4 a9ff 5301 a9f8 5302 a2ff 9a 9c0020 9c0120 9c0220 00 ea")
    if not speed:
        main = main[:1] + bytes([0x54]) + main[2:]  # CSL before enabling IRQ
    main += bytes.fromhex("0305 1308 2300 ad0000 9c0214 a9") + bytes([reload])
    main += bytes.fromhex("8d000c a901 8d010c 58 ea 80fd")
    put(0xE000, main)
    for pc, counter, stack, ack in (
        (0xE100, 0, 0x40, "9c0314"),  # timer acknowledge
        (0xE140, 1, 0x44, "ad0000 a902 8d0214"),  # VDC status read
        (0xE180, 2, 0x48, ""),  # BRK only, IRQ2 line remains inactive
    ):
        code = bytearray.fromhex("ba")  # TSX. Copy the actual frame pushed by the core.
        for offset in (1, 2, 3):
            code.extend([0xBD, offset, 0x21, 0x8D, stack + offset - 1, 0x20])
        code.extend([0xEE, counter, 0x20])
        code.extend(bytes.fromhex(ack + "40"))
        put(pc, code)
    for addr, target in (
        (0xFFF6, 0xE180),
        (0xFFF8, 0xE140),
        (0xFFFA, 0xE100),
        (0xFFFC, 0xE1C0),
        (0xFFFE, 0xE000),
    ):
        put(addr, target.to_bytes(2, "little"))
    path.write_bytes(rom)


def history(w):
    state = w.call("get_state")["pce_accepted_irqs"]
    assert (
        state["valid"] and state["domain"] == "pce.master_clock" and state["epoch"] > 0
    )
    assert [x["index"] for x in state["events"]] == list(
        range(state["first_retained"], state["accepted"])
    )
    assert state["first_retained"] == max(0, state["accepted"] - state["capacity"])
    return state


def ram(w, address, length):
    return bytes.fromhex(
        w.call("read_memory", dict(memory_type="ram", address=address, length=length))[
            "hex"
        ]
    )


def verify(args, out, dense, speed):
    rom = out / "irq.pce"
    cartridge(rom, 0 if dense else 31, speed)
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCE_DIRECT_PAD="1",
    )
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)
        initial = history(w)
        assert initial["accepted"] == 0
        receipt, fences, _, instructions = dispatch_window(
            w.call,
            args.bin / "emucap",
            out,
            w.call("status"),
            "reset_release",
            "pce",
            100_000,
        )
        current = history(w)
        assert current["accepted"] and current["epoch"] == fences[0]["payload"]["epoch"]
        assert (current["first_retained"] > 0) == dense
        by_ordinal = {r["payload"]["ordinal"]: r for r in instructions}
        for e in current["events"]:
            row = by_ordinal[e["next_cpu_ordinal"]]
            r = row["payload"]
            assert (
                r["epoch"] == current["epoch"] and row["clock"]["tick"] == e["end_tick"]
            )
            assert r["pc"] == e["handler_pc"] and r["opcode"] == 0xBA
            assert (
                r["s"] == e["handler_sp"] == (e["sp"] - 3) % 256
                and r["p"] == e["handler_p"]
            )
            assert (e["handler_p"] & ~0x10) == (e["pushed_p"] | 4) & ~0x28 and e[
                "speed"
            ] == speed
            assert e["start_tick"] + (24 if speed else 96) == e["end_tick"]
            assert e["stack_mpr"] == 0xF8 and e["vector_mpr"] == 0
            assert (
                int.from_bytes(
                    rom.read_bytes()[e["vector"] & 8191 : (e["vector"] & 8191) + 2],
                    "little",
                )
                == r["pc"]
            )
        counts = ram(w, 0, 3)
        assert counts[2] == 1 and counts[0] and counts[1]
        assert current["accepted"] == sum(counts[:2])
        if not dense:
            assert {e["vector"] for e in current["events"]} == {0xFFF8, 0xFFFA}
            for vector, address in ((0xFFFA, 0x40), (0xFFF8, 0x44)):
                last = next(
                    e for e in reversed(current["events"]) if e["vector"] == vector
                )
                assert ram(w, address, 3) == bytes(
                    [last["pushed_p"], last["pc"] & 255, last["pc"] >> 8]
                )
        assert ram(w, 0x48, 1)[0] & 0x10  # BRK sets B in the pushed frame
        save = out / "resume.mcs"
        w.call("save_state", dict(path=str(save)))
        w.call("step", dict(unit="frames", count=1))
        following = history(w)
        w.call("load_state", dict(path=str(save)))
        loaded = history(w)
        assert (
            loaded["epoch"] != following["epoch"]
            and loaded["accepted"] == 0
            and not loaded["events"]
        )
        w.call("step", dict(unit="frames", count=1))
        restored = history(w)
        assert following["accepted"] - current["accepted"] == restored["accepted"]
        keep = lambda x: {
            k: v for k, v in x.items() if k not in ("index", "next_cpu_ordinal")
        }
        assert [
            keep(x) for x in following["events"] if x["index"] >= current["accepted"]
        ] == [keep(x) for x in restored["events"]]
        (out / "result.json").write_text(
            json.dumps(
                dict(
                    launch=launch["host_build"],
                    accepted=current,
                    following=following,
                    restored=restored,
                    instructions=receipt["instruction_records"],
                    counts=list(counts),
                ),
                indent=2,
            )
        )
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    for case, dense, speed in (
        ("high", False, 1),
        ("overflow", True, 1),
        ("low", False, 0),
    ):
        folder = args.output.resolve() / case
        folder.mkdir(parents=True)
        verify(args, folder, dense, speed)
