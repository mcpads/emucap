#!/usr/bin/env python3
"""Exercise Xbox PM GPIO field-pin snapshots with real-mode IN instructions and native VMState."""

import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


class Machine:
    def __init__(self, binary, config, disc, log):
        self.binary, self.config, self.disc = binary, config, disc
        self.log = log

    def __enter__(self):
        self.stack = contextlib.ExitStack()
        try:
            self.open()
            return self
        except BaseException:
            self.stack.close()
            raise

    def open(self):
        log = self.stack.enter_context(self.log.open("wb"))
        # Unix socket paths are limited on macOS; evidence/output paths can be long.
        session = Path(
            self.stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp"))
        )
        qmp, gdb = session / "q", session / "g"
        self.process = subprocess.Popen(
            [
                self.binary,
                "-config_path",
                self.config,
                "-dvd_path",
                self.disc,
                "-emucap-hidden",
                "-S",
                "-accel",
                "tcg,thread=single",
                "-icount",
                "shift=3,align=off,sleep=off",
                "-rtc",
                "clock=vm",
                "-qmp",
                f"unix:{qmp},server=on,wait=off",
                "-gdb",
                f"unix:{gdb},server=on,wait=off",
            ],
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        self.stack.callback(self.stop)
        for endpoint in (qmp, gdb):
            until = time.monotonic() + 30
            while not endpoint.exists():
                require(
                    self.process.poll() is None and time.monotonic() < until,
                    f"xemu did not open {endpoint} (see {self.log})",
                )
                time.sleep(0.02)
        q = self.stack.enter_context(socket.socket(socket.AF_UNIX))
        q.settimeout(60)
        q.connect(str(qmp))
        self.q = self.stack.enter_context(q.makefile("rwb", buffering=0))
        require("QMP" in json.loads(self.q.readline()), "missing native QMP greeting")
        self.cmd("qmp_capabilities")
        g = self.stack.enter_context(socket.socket(socket.AF_UNIX))
        g.settimeout(20)
        g.connect(str(gdb))
        self.g = self.stack.enter_context(g.makefile("rwb", buffering=0))

    def stop(self):
        self.process.terminate()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()

    def __exit__(self, *exc):
        self.stack.close()

    def cmd(self, name, **args):
        self.q.write(json.dumps({"execute": name, "arguments": args}).encode() + b"\n")
        while True:
            r = json.loads(self.q.readline())
            require("error" not in r, f"{name}: {r}")
            if "return" in r:
                return r["return"]

    def rsp(self, payload):
        p = payload.encode()
        self.g.write(b"$" + p + f"#{sum(p) % 256:02x}".encode())
        while True:
            c = self.g.read(1)
            require(c, "closed GDB connection")
            if c == b"$":
                break
        data = bytearray()
        while True:
            c = self.g.read(1)
            require(c, "closed GDB response")
            if c == b"#":
                break
            data += c
        require(
            int(self.g.read(2), 16) == sum(data) % 256,
            "invalid native response checksum",
        )
        self.g.write(b"+")
        return data.decode()

    def step(self):
        require(self.rsp("s").startswith(("T05", "S05")), "unexpected GDB stop")

    def regs(self):
        b = bytes.fromhex(self.rsp("g"))
        return int.from_bytes(b[:4], "little"), int.from_bytes(b[32:36], "little")

    def setup(self):
        for _ in range(4):
            self.step()
        require(
            self.regs()[1] == 0x700, "requires the generated dispatch reset firmware"
        )
        # Set LPC (00:01.0) BAR0 at 0x8000 and enable PCI I/O space in guest code.
        ins = [
            "fa",
            "baf80c",
            "66b810080080",
            "66ef",
            "bafc0c",
            "66b801800000",
            "66ef",
            "baf80c",
            "66b804080080",
            "66ef",
            "bafc0c",
            "b80100",
            "ef",
            "bac080",
        ]
        setup = bytes.fromhex(" ".join(ins))
        code = setup + bytes([0xEC]) * 16 + bytes([0xF4])
        require(
            self.rsp(f"M700,{len(code):x}:{code.hex()}") == "OK",
            "could not install guest fixture",
        )
        for _ in ins:
            self.step()
        require(self.regs()[1] == 0x700 + len(setup), "unexpected port read start")

    def read_pin(self):
        _, ip = self.regs()
        require(self.rsp(f"m{ip:x},1") == "ec", "expected IN AL,DX")
        self.step()
        eax, next_ip = self.regs()
        require(next_ip == ip + 1, "guest did not retire GPIO read")
        return eax & 0xFF

    def snapshot(self, action, tag):
        s = self.cmd("human-monitor-command", **{"command-line": f"{action} {tag}"})
        require(not s.strip(), f"{action} {tag}: {s}")
        require(not self.cmd("query-status")["running"], "snapshot resumed the VM")


def main(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    f = args.firmware.resolve(strict=True)
    for name in ("xemu_eeprom.bin", "xbox_hdd.qcow2"):
        shutil.copy2(f / name, out / name)
    config = out / "xemu.toml"
    with config.open("w") as fp:
        fp.write(
            "[general]\nshow_welcome = false\n[audio]\nvolume_limit = 0\n[sys.files]\n"
        )
        for key, path in [
            ("bootrom_path", f / "mcpx_1.0.bin"),
            ("flashrom_path", f / "Complex_4627.bin"),
            ("eeprom_path", out / "xemu_eeprom.bin"),
            ("hdd_path", out / "xbox_hdd.qcow2"),
        ]:
            fp.write(f"{key} = {json.dumps(str(path))}\n")
    results = {}

    def instance(binary, label):
        return Machine(
            binary.resolve(strict=True),
            config,
            args.content.resolve(strict=True),
            out / (label + ".log"),
        )

    if args.legacy_bin:
        with instance(args.legacy_bin, "legacy") as vm:
            vm.setup()
            require(vm.read_pin() == 32, "legacy first read")
            vm.snapshot("savevm", "legacy")
    with instance(args.bin, "writer") as vm:
        vm.setup()
        require(vm.read_pin() == 32, "new instance first read")
        if args.legacy_bin:
            vm.snapshot("loadvm", "legacy")
            results["legacy_fallback"] = vm.read_pin()
            require(
                results["legacy_fallback"] == 32,
                "missing v1 pin did not default to reset phase",
            )
        vm.snapshot("savevm", "odd")
        require(vm.read_pin() == 0, "second read")
        vm.snapshot("savevm", "even")
        require(vm.read_pin() == 32, "third read")
        for tag, expect in [("even", [32, 0]), ("odd", [0, 32])]:
            vm.snapshot("loadvm", tag)
            results["writer_" + tag] = [vm.read_pin(), vm.read_pin()]
            require(
                results["writer_" + tag] == expect,
                f"restored {tag} phase: expected {expect}, read {results['writer_' + tag]}",
            )
    with instance(args.bin, "reader") as vm:
        vm.setup()
        require(vm.read_pin() == 32, "independent reset phase")
        for tag, expect in [("odd", [0, 32]), ("even", [32, 0])]:
            vm.snapshot("loadvm", tag)
            results["reader_" + tag] = [vm.read_pin(), vm.read_pin()]
            require(
                results["reader_" + tag] == expect,
                f"fresh process restored {tag}: expected {expect}, read {results['reader_' + tag]}",
            )
        require(vm.read_pin() == 32, "reset precondition requires a high field pin")
        vm.cmd("system_reset")
        vm.setup()
        require(vm.read_pin() == 32, "soft reset did not reset pin")
        results["reset_first_read"] = 32
    (out / "result.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "content", "firmware", "output", "legacy-bin"):
        p.add_argument("--" + name, type=Path, required=name != "legacy-bin")
    main(p.parse_args())
