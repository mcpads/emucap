"""Check the actual DeSmuME main RAM write, code service and decoder order."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

from dma_executable import program
from dma_fixture import channels, native_fixture
from processor_clock import cartridge, free_port


def run(binary, work):
    rom = work / "word.nds"
    cartridge(
        rom,
        [
            program(cpu, chan, width, src, dst)
            for cpu, chan, width, src, dst, _ in channels()
        ],
    )
    ports = [free_port(), free_port()]
    token = secrets.token_hex(24)
    with ExitStack() as stack:
        log = stack.enter_context((work / "native.log").open("wb"))
        proc = subprocess.Popen(
            [
                binary,
                "--arm9gdb",
                str(ports[0]),
                "--arm7gdb",
                str(ports[1]),
                "--disable-sound",
                rom,
            ],
            cwd=work,
            stdout=log,
            stderr=log,
            env=dict(os.environ, EMUCAP_NATIVE_DEBUG_TOKEN=token),
        )

        def stop():
            proc.terminate()
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

        stack.callback(stop)
        stubs = [native_fixture.Stub(port) for port in ports]
        for stub in stubs:
            stack.callback(stub.close)
            assert stub.command("qEmucap,auth:" + token.encode().hex()) == "OK"
        command = stubs[0].command

        def step():
            assert command("QEmucap,framestep:1").startswith(("S", "T"))
            for _ in range(100):
                if "parked" in command("qEmucap,haltstate"):
                    return
                time.sleep(0.005)
            raise RuntimeError("scheduler still running")

        def req(s):
            return command("qEmucap,ramWord" + s)

        assert req("Version") == "NWR1"
        step()
        result = {}
        for cpu, ch, width, src, dst, _ in channels():
            assert int(req(f"Start:{dst},64")) > 0
            step()
            n = int(req("Finish"))
            rows = [list(map(int, req(f"Row:{i}").split())) for i in range(n)]
            index = {r[0]: r for r in rows}
            assert list(index) == list(range(1, n + 1))
            dispatch = [r for r in rows if r[1] == 5 and r[6] == dst]
            assert [r[9] & 255 for r in dispatch] == [7, 7, 9], rows
            for d in dispatch:
                service = index[d[10]]
                assert (
                    service[1] == 4 and service[0] < d[0] and service[6:10] == d[6:10]
                )
                for lane, sid in enumerate(service[13 : 13 + width]):
                    writer = index[sid]
                    assert writer[1] in (1, 2) and writer[0] < service[0]
                    assert (
                        writer[9] >> (8 * (service[7] + lane - writer[7])) & 255
                    ) == (d[9] >> (8 * lane) & 255)
            services = [index[r[10]] for r in dispatch]
            last = [index[s[13]] for s in services]
            assert last[0][1] == 2 and last[0][11:13] == [ch, src], last
            rewritten = 0 if cpu else 2
            assert index[services[1][13 + rewritten]][12] == src + 16
            assert last[2][1] == 1 and last[2][10] and last[2][8:10] == [1, 9]
            assert req("Clear") == "OK"
            result[("arm9", "arm7")[cpu]] = rows
        state = str(work / "s.state").encode().hex()
        assert command("QEmucap,savestate:" + state) == "OK"
        assert int(req("Start:33685504,8")) > 0
        assert command("QEmucap,loadstate:" + state) == "OK"
        assert req("Finish") == "TRACE_LOST" and req("Clear") == "OK"
        assert int(req("Start:33685504,1")) > 0
        step()
        assert req("Finish") == "TRACE_LOST" and req("Clear") == "OK"
        assert req("Start:33554433,16") == "BAD_ARGS"
        return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, required=True)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="nds-ram-origin-") as tmp:
        print(json.dumps(run(a.binary.resolve(), Path(tmp))))
