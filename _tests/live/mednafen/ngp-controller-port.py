"""Read the built-in NGP controller from guest code, including overlapping operands."""
import argparse
import importlib
import json
from pathlib import Path
import tempfile

from host_identity import ROOT

saved = importlib.import_module("ngp-saved-dispatch")
keypad = importlib.import_module("wswan-keypad")


def cartridge(path, color):
    rom = bytearray(65536)
    rom[0x1c:0x20] = (0x200100).to_bytes(4, "little")
    rom[0x23] = 0x10 if color else 0
    rom[0x24:0x30] = b"EMUCAP PORT "
    # Clobber the BIOS shadow and try writing to the read-only controller.
    # Store one byte, one aligned word, and an unaligned long spanning the port.
    body = bytes.fromhex("""
        f1 826f 00 a5  f1 b000 00 ff
        c1 b000 21  f1 0042 41
        d1 b000 20  f1 0242 50
        e1 af00 20  f1 0442 60
        c1 826f 21  f1 0842 41
        1b 000120
    """)
    rom[0x100:0x100 + len(body)] = body
    path.write_bytes(rom)


def verify_replay(args, work, rom):
    with saved.launch(args, work / (rom.suffix[1:] + "-replay"), rom) as (w, _):
        debug = keypad.cursor(w, "tlcs_data_operand_read_b0")
        saved.debug(w, "set_input", buttons=["a", "left"])
        w.call("step", {"unit": "instructions", "count": 2})
        state = work / (rom.suffix[1:] + "-cpu.mcs")
        w.call("save_state", {"path": str(state)})
        samples = []
        for steps in ([6], [2, 2, 2]):
            w.call("load_state", {"path": str(state)})
            cursor = debug("read_input_polls", {})
            assert cursor["last_sequence"] == 0
            keypad.plan(debug, cursor, [0xb1], [1], error=True)
            keypad.plan(debug, cursor, [0xb0], [0x80], error=True)
            keypad.plan(debug, cursor, [0xb0] * 3, [0x03, 0x14, 0x60])
            for count in steps:
                w.call("step", {"unit": "instructions", "count": count})
            page = debug("read_input_polls", {})
            assert page["valid"] and page["replay_remaining"] == page["dropped_before_cursor"] == 0
            rows = page["entries"]
            assert [r["width"] for r in rows] == [1, 2, 4], rows
            assert [r["operand_address"] for r in rows] == [0xb0, 0xb0, 0xaf]
            assert [r["controller_word"] for r in rows] == [3, 0x14, 0x60]
            assert all(r["replayed"] and r["native_word"] == 0x14 for r in rows)
            assert [r["cpu_ordinal"] for r in rows] == [0, 2, 4]
            data = bytes.fromhex(w.call("read_memory", {"memory_type": "ram", "address": 0x200, "length": 8})["hex"])
            assert (data[0], data[2:4], data[4:8]) == (3, bytes([0x14, 0]), bytes([0, 0x60, 0, 0])), data.hex()
            keypad.plan(debug, cursor, [0xb0], [2], error=True)
            samples.append(rows)
        assert samples[0] == samples[1]
        return samples[0]


def verify(args, work, color):
    rom = work / ("pad.ngc" if color else "pad.ngp")
    cartridge(rom, color)
    outcomes = []
    with saved.launch(args, work / rom.stem / ("color" if color else "mono"), rom) as (w, session):
        state = work / "held-state.mcs"

        def advance(buttons, expected):
            saved.debug(w, "set_input", buttons=buttons)
            result = w.call("step", {"unit": "frames", "count": 1})
            assert result["status"] == "completed", result
            data = bytes.fromhex(w.call("read_memory", {"memory_type": "ram", "address": 0x200, "length": 9})["hex"])
            assert (data[0], data[2:4], data[4:8], data[8]) == (
                expected, bytes([expected, 0]), bytes([0, expected, 0, 0]), 0xa5
            ), data.hex()
            outcomes.append(data.hex())

        advance(["a", "left"], 0x14)
        w.call("save_state", {"path": str(state)})
        advance(["b", "option"], 0x60)
        w.call("load_state", {"path": str(state)})
        advance(["right"], 8)
        advance([], 0)
    return {"host": session["host_build"], "guest_ram": outcomes, "restored_polls": verify_replay(args, work, rom)}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="ngp-controller-port-") as tmp:
        folder = Path(tmp)
        (folder / "pad").mkdir()
        result = {name: verify(args, folder, name == "color") for name in ["mono", "color"]}
    args.output.write_text(json.dumps(result, indent=2) + "\n")
