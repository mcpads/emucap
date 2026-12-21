#!/usr/bin/env python3
"""Compare native USB publication, per-report replay and actual guest OHCI data."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
from unittest.mock import patch

from gpio_restore import Machine
from instruction_count import fixture


def frame(vm):
    vm.cmd("xemu-emucap-arm-frame-step", count=1)
    assert vm.rsp("c").startswith(("T", "S"))


def run(args, work):
    firmware, disc = fixture(work, args.hdd_template)
    (firmware / "eeprom.bin").write_bytes(bytes(256))
    config = work / "xemu.toml"
    with config.open("w") as out:
        out.write('[general]\nshow_welcome = false\n[input.bindings]\nport1 = "keyboard"\n[sys.files]\n')
        for key, filename in [("bootrom", "mcpx_1.0.bin"), ("flashrom", "Complex_4627.bin"),
                              ("eeprom", "eeprom.bin"), ("hdd", "xbox_hdd.qcow2")]:
            out.write(f"{key}_path = {json.dumps(str(firmware / filename))}\n")
    binary = work / "guest.bin"
    subprocess.run(["nasm", "-f", "bin", Path(__file__).with_name("xid_control.asm"), "-o", binary], check=True)
    code = binary.read_bytes()
    result = {}
    with patch.dict(os.environ, EMUCAP_XEMU_GUEST_DISPATCH="1"), Machine(args.native, config, disc, work / "xemu.log") as vm:
        def cmd(op, arg=0, limit=0):
            return vm.cmd("xemu-emucap-dispatch", operation=op, argument=arg, limit=limit)["text"]
        def numbers(op):
            return list(map(int, cmd(op).split()))
        for _ in range(4):
            vm.step()
        assert vm.regs()[1] == 0x700
        assert vm.rsp(f"M700,{len(code):x}:" + code.hex()) == "OK"
        frame(vm)
        assert int.from_bytes(bytes.fromhex(vm.rsp("m5000,4")), "little") > 8
        vm.snapshot("savevm", "usb-field")
        neutral = "0014" + "00" * 18
        report = "00141100ff00000000ff80002efb000000000000"
        for mode in ["observe", "replay", "wrong-endpoint"]:
            if mode != "observe":
                vm.snapshot("loadvm", "usb-field")
            saved_frame, epoch, cpu, _ = numbers("position")
            start = numbers("xid-status")[1]
            assert cmd("xid-arm", epoch, int(mode != "observe")) == "ok"
            if mode != "observe":
                assert cmd("xid-plan:" + "ff" * 20, 0, 20) == "refused"
                for _ in range(result["observe"]["count"]):
                    assert cmd("xid-plan:" + report, int(mode == "wrong-endpoint"), 20) == "ok"
            assert list(map(int, cmd("start", saved_frame, 8000000).split()))[2] == cpu
            frame(vm)
            end = list(map(int, cmd("finish", saved_frame+1).split()))
            current_epoch, stop, next_cpu, count, consumed, failed = numbers("xid-status")
            assert end[2] == next_cpu and current_epoch == epoch and count == stop-start > 0
            assert consumed == (count if mode == "replay" else 0) and failed == int(mode == "wrong-endpoint")
            frontiers = []
            for index in range(count):
                fields = cmd("xid-row", index).split()
                ordinal, frontier, tick, transfer, length, replayed = map(int, fields[:6])
                assert ordinal == start+index and cpu <= frontier <= next_cpu and (transfer,length) == (0,20)
                assert replayed == int(mode == "replay")
                assert fields[6:] == [neutral, report if mode == "replay" else neutral]
                frontiers.append([frontier, tick])
            assert frontiers == sorted(frontiers)
            guest = vm.rsp("m3400,14").lower()
            assert guest == (report if mode == "replay" else neutral), guest
            assert cmd("clear") == "ok" and cmd("xid-clear") == "ok"
            result[mode] = dict(count=count, consumed=consumed, guest=guest, first=frontiers[0], last=frontiers[-1])
    result["native_sha256"] = hashlib.sha256(args.native.read_bytes()).hexdigest()
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native", type=Path, required=True)
    p.add_argument("--hdd-template", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-xid-native-") as tmp:
        result = run(args, Path(tmp).resolve())
    args.output.write_text(json.dumps(result, indent=2) + "\n")
