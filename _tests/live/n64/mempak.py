#!/usr/bin/env python3
"""Read the Controller Pak ID over SI in independent managed N64 sessions."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time

from input_poll_replay import CODE, COMMAND, RESULT, ROOT, Witness, address, bytes_for, free_port, guest
from observation_speed import core_binary

# Mupen64Plus 2.6.0, first 32-byte ID block on controller zero with the
# netplay seed. Check the bytes observed by the guest, including both sums.
EXPECTED_ID = "890cb02eb63ed71a5c10868d74dd2b603524cb7b67430e1b1226443a395014f0"


def run(args, name, fixed):
    folder = args.output / name
    folder.mkdir()
    home = folder / "home"
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(home),
               EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_M64P_ROOT=str(args.native),
               EMUCAP_M64P_BIN=str(core_binary(args.bin, "emucap-mupen64plus")))
    w = Witness(folder, env, core_binary(args.bin, "emucap-mcp"))
    media = args.native / "m64p_test_rom.v64"
    launch = None

    def write(offset, data):
        w.call("write_memory", dict(memory_type="rdram", address=offset, hex=data.hex()))

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("n64", media, execution_profile="instruction_recording" if fixed else None)
        status = w.call("status")
        assert status["runtime_instance"]["launch_id"] == launch["launch_id"]
        host = status["emulator_identity"]["host_build"]
        components = host["runtime_components"]
        assert components["save_storage"] == "empty_generation"
        if fixed:
            assert components["randomize_pi_si_interrupt"] is False and components["mempak_seed"] == 0
        else:
            assert "mempak_seed" not in components and "randomize_pi_si_interrupt" not in components

        assert w.call("step", dict(unit="frames", count=1))["frame"] == 1
        # Leave the rendered-task callback before touching the next opcode.
        assert w.call("step", dict(unit="instructions", count=1))["status"] == "completed"
        program, end = guest(1)
        initial = w.call("get_state")["execution_context"]["address_translation"]["physical_address"]
        assert initial is not None and not CODE - 64 <= initial < RESULT + 64
        write(initial, bytes_for(address(8, 0x80000000 | CODE) + [0x01000008, 0]))
        write(CODE, program)
        # Three outgoing bytes, 32 payload bytes and one reply checksum.
        # The address includes the five-bit address check for block 0x20.
        command = bytearray(64)
        command[:5] = bytes.fromhex("03 21 02 00 35")
        command[38] = 0xFE
        command[-1] = 1
        write(COMMAND, command)
        bp = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu", start=end,
                                           end=end, pause_on_hit=True))
        try:
            w.call("resume")
            deadline = time.monotonic() + 30
            while w.call("status")["state"] != "frozen":
                if time.monotonic() > deadline:
                    w.call("pause")
                    w.call("get_state")
                    raise RuntimeError("Controller Pak guest did not reach the SI completion point")
                time.sleep(0.02)
            assert w.call("get_state")["state"]["pc"] == end
        finally:
            w.call("clear_breakpoint", {"id": bp["id"]})
        reply = w.call("read_memory", dict(memory_type="rdram", address=COMMAND, length=38))
        data = bytes.fromhex(reply["hex"])
        assert data[:5] == command[:5] and len(data) == 38
        block = data[5:37]
        digest = hashlib.sha256(block).hexdigest()
        assert block[24:28] == bytes.fromhex("00 01 01 00")
        if fixed:
            assert digest == EXPECTED_ID, digest
        saves, = [p for p in home.rglob("saves") if p.parent.name == "mupen64plus"]
        assert saves.resolve().is_relative_to(home.resolve()) and not saves.is_symlink()
        return dict(id_sha256=digest, runtime_components_sha256=host["runtime_components_sha256"],
                    launch_id=launch["launch_id"])
    finally:
        try:
            if launch:
                stop = w.call("stop", {"launch_id": launch["launch_id"]})
                assert stop["launch_id"] == launch["launch_id"] and stop["stopped"] and stop["processes"]["completed"]
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output = args.output.resolve()
    args.native = args.native.resolve(strict=True)
    args.bin = args.bin.resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)
    a = run(args, "first", True)
    ordinary = run(args, "default", False)
    b = run(args, "fresh", True)
    assert len({x["launch_id"] for x in (a, ordinary, b)}) == 3
    assert a["runtime_components_sha256"] == b["runtime_components_sha256"] != ordinary["runtime_components_sha256"]
    assert a["id_sha256"] == b["id_sha256"]
    (args.output / "result.json").write_text(json.dumps([a, ordinary, b], indent=2) + "\n")


if __name__ == "__main__":
    main()
