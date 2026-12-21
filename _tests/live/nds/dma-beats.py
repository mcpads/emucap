#!/usr/bin/env python3
"""Confirm scheduler-ordered native DMA rather than CPU copying the same RAM."""

import argparse
import json
import os
from pathlib import Path
import secrets
import struct
import subprocess
import tempfile
import time
from contextlib import ExitStack

from dma_fixture import channels, make, native_fixture as host


def run(binary, folder, enabled):
    folder.mkdir()
    rom = folder / "ram.nds"
    make(rom, enabled)
    ports = [host.free_port(), host.free_port()]
    token = secrets.token_hex(24)
    with ExitStack() as stack:
        log = stack.enter_context((folder / "native.log").open("wb"))
        p = subprocess.Popen(
            [
                str(binary),
                "--arm9gdb",
                str(ports[0]),
                "--arm7gdb",
                str(ports[1]),
                "--disable-sound",
                str(rom),
            ],
            cwd=folder,
            stdout=log,
            stderr=log,
            env=dict(os.environ, EMUCAP_NATIVE_DEBUG_TOKEN=token),
        )

        def stop():
            p.terminate()
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()

        stack.callback(stop)
        stubs = []
        for port in ports:
            stub = host.Stub(port)
            stack.callback(stub.close)
            stubs.append(stub)
            assert stub.command("qEmucap,auth:" + token.encode().hex()) == "OK"
        cmd = stubs[0].command

        def numbers(q):
            return list(map(int, cmd("qEmucap," + q).split()))

        def frame():
            assert cmd("QEmucap,framestep:1").startswith(("S", "T"))
            for _ in range(100):
                if "parked" in cmd("qEmucap,haltstate"):
                    return
                time.sleep(0.002)
            raise AssertionError("not parked")

        assert cmd("qEmucap,dmaVersion") == "NDMA1"
        frame()
        results = []
        for limit in (128, 1):
            opened = numbers("tracePosition")
            epoch, start = numbers("dmaCursor")
            assert numbers(f"dmaStart:{opened[0]},100000,{limit}") == opened + [start]
            frame()
            epoch2, end = numbers("dmaCursor")
            assert epoch == epoch2 and end - start == (7 if enabled else 0), (
                epoch,
                start,
                end,
            )
            if enabled and limit == 1:
                assert (
                    cmd("qEmucap,traceFinish") == "TRACE_LOST"
                    and cmd("qEmucap,dmaFinish") == "TRACE_LOST"
                )
                break
            close = numbers("traceFinish")
            assert close[:-1] == numbers("tracePosition")
            assert numbers("dmaFinish") == [epoch, start, end]
            ins = []
            for cpu, k in enumerate((3, 5)):
                num = close[k] - opened[k]
                assert 0 < num < 256, num
                ins.extend(
                    (r[1], cpu, r[0], r[3], r[4])
                    for r in struct.iter_unpack(
                        "<3Q49I", bytes.fromhex(cmd(f"qEmucap,tracePart:{cpu},0,{num}"))
                    )
                )
            ins.sort()
            assert [r[0] for r in ins] == list(range(opened[2], close[2]))
            rows = []
            if end > start:
                data = numbers(f"dmaRead:{epoch},{start},{end - start}")
                rows = [data[i : i + 14] for i in range(0, len(data), 14)]
            for cpu, ch, width, src, dst, expected in channels():
                observed = [r for r in rows if r[5] == cpu]
                for i, r in enumerate(observed):
                    assert r[6:] == [
                        ch,
                        0,
                        width,
                        src + i * width,
                        dst + i * width,
                        expected[i],
                        i,
                        len(expected),
                    ], r
                    prefix = [t for t in ins if t[0] < r[1]]
                    assert r[2:4] == [
                        opened[k] + sum(t[1] == j for t in prefix)
                        for j, k in enumerate((3, 5))
                    ]
                assert len(observed) == (len(expected) if enabled else 0)
                image = b"".join(v.to_bytes(width, "little") for v in expected)
                assert bytes.fromhex(cmd(f"m{src:x},{len(image):x}")) == image
                actual = bytes.fromhex(cmd(f"m{dst:x},{len(image):x}"))
                assert actual == (image if enabled else bytes(len(image))), actual
            assert [r[0] for r in rows] == list(range(start, end)) and rows == sorted(
                rows, key=lambda r: (r[1], r[0])
            )
            results.append(dict(epoch=epoch, opening=opened, closing=close, rows=rows))
            assert cmd("qEmucap,traceClear") == "OK"
    return results


if __name__ == "__main__":
    pp = argparse.ArgumentParser()
    pp.add_argument("--binary", required=True, type=Path)
    pp.add_argument("--output", required=True, type=Path)
    a = pp.parse_args()
    with tempfile.TemporaryDirectory(prefix="nds35-native-") as tmp:
        out = {
            str(v): run(a.binary.resolve(), Path(tmp) / str(v), v)
            for v in (True, False)
        }
    a.output.write_text(json.dumps(out, indent=2) + "\n")
