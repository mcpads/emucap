#!/usr/bin/env python3
"""Close the armed native owner, then advance the same VM with a new PINE client."""

import argparse
import hmac
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import sys
import tempfile
import time

from pcsx2_sio2_guest import RESULTS, fixture


class Client:
    def __init__(self, endpoint, key):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(30)
        self.sock.connect(endpoint)
        nonce = secrets.token_bytes(16)
        reply = self.call(0xA0, nonce)

        def proof(role):
            fields = (b"emucap-pcsx2-pine-auth-v1", role, nonce, reply[:16])
            return hmac.digest(
                key, b"".join(len(v).to_bytes(8, "big") + v for v in fields), "sha256"
            )

        assert hmac.compare_digest(reply[16:], proof(b"server"))
        assert self.call(0xA1, proof(b"client")) == b""

    def call(self, op, data=b""):
        self.sock.sendall(struct.pack("<IB", 5 + len(data), op) + data)

        def read(n):
            buf = bytearray()
            while len(buf) < n:
                part = self.sock.recv(n - len(buf))
                if not part:
                    raise EOFError("PINE socket closed")
                buf.extend(part)
            return bytes(buf)

        n = struct.unpack("<I", read(4))[0]
        assert 5 <= n <= 1024 * 1024
        reply = read(n - 4)
        if reply[0] != 0:
            raise ValueError(f"native command {op:x} declined")
        return reply[1:]

    def trace(self, op, data=b""):
        r = self.call(op, data)
        assert r[:4] == struct.pack("<I", 1), (op, r[:4])
        return r[4:]

    def u32(self, addr):
        return struct.unpack("<I", self.call(2, struct.pack("<I", addr)))[0]

    def step(self, n):
        self.call(0x83, struct.pack("<I", n))


def run(a):
    with tempfile.TemporaryDirectory(prefix="sio2-owner-", dir="/tmp") as name:
        root = Path(name).resolve()
        data = root / "data"
        bios = a.bios.resolve()
        ini = data / "inis" / "PCSX2.ini"
        ini.parent.mkdir(parents=True)
        ini.write_text(f"""[UI]
SettingsVersion = 1
SetupWizardIncomplete = false
ConfirmShutdown = false
[Folders]
Bios = {bios.parent}
[Filenames]
BIOS = {bios.name}
[EmuCore]
EnablePINE = true
PINESlot = 29110
EnableDiscordPresence = false
[EmuCore/CPU/Recompiler]
EnableEE = false
[SPU2/Output]
OutputMuted = true
""")
        game = root / "sio2.elf"
        fixture(game)
        token = secrets.token_hex(32)
        env = dict(
            os.environ,
            EMUCAP_PCSX2_DATAROOT=str(data),
            HOME=str(root),
            EMUCAP_NATIVE_DEBUG_TOKEN=token,
        )
        env["TMPDIR" if sys.platform == "darwin" else "XDG_RUNTIME_DIR"] = str(root)
        with (root / "native.log").open("w") as log:
            proc = subprocess.Popen(
                [
                    a.native,
                    "-batch",
                    "-fastboot",
                    "-nofullscreen",
                    "-nogui",
                    "--",
                    game,
                ],
                env=env,
                stdout=log,
                stderr=log,
            )
        try:
            deadline = time.monotonic() + 30
            endpoint = root / "pcsx2.sock.29110"
            while not endpoint.exists():
                if proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("native PINE startup failed")
                time.sleep(0.05)
            owner = Client(str(endpoint), token.encode())
            while True:
                try:
                    owner.call(0x81)
                    break
                except ValueError:
                    if time.monotonic() > deadline:
                        raise
                    time.sleep(0.05)
            owner.step(240)
            base = owner.u32(RESULTS)
            assert base > 0
            position = struct.unpack("<5Q", owner.trace(0xAB))
            assert owner.trace(
                0xA5, struct.pack("<QI", position[0], 16000000)
            ) == struct.pack("<4Q", *position[:4])
            plan = bytes(2 * 1024)
            assert owner.trace(
                0xAC, struct.pack("<QII", position[0], 1, 1024) + plan
            ) == struct.pack("<5Q", *position)
            owner.sock.close()
            replacement = Client(str(endpoint), token.encode())
            replacement.step(1)
            end = replacement.u32(RESULTS)
            assert base < end <= base + 256
            for i in range(base, end):
                addr = RESULTS + 0x100 + 8 * (i % 256)
                data = struct.pack(
                    "<II", replacement.u32(addr), replacement.u32(addr + 4)
                )[:5]
                assert data == bytes.fromhex("ff415affff"), (i, data)
            receipt = struct.unpack("<7Q", replacement.trace(0xAD))
            assert receipt[4] - position[4] == end - base and receipt[5:] == (0, 1), (
                receipt
            )
            replacement.trace(0xA2)
            replacement.sock.close()
            return dict(
                first_guest_count=base,
                last_guest_count=end,
                native_new_responses=end - base,
                applied_plan_rows=receipt[5],
                lost=receipt[6],
                actual_guest_response="ff415affff",
            )
        finally:
            proc.terminate()
            try:
                proc.wait(10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for n in ["native", "bios", "output"]:
        p.add_argument("--" + n, type=Path, required=True)
    a = p.parse_args()
    a.output.write_text(json.dumps(run(a), indent=2) + "\n")
