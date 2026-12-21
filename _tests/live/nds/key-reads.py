#!/usr/bin/env python3
"""Both interpreter CPUs read the key registers in a VBlank IRQ and store actual responses."""
import argparse
from contextlib import ExitStack
import importlib
import json
import os
from pathlib import Path
import secrets
import struct
import subprocess
import time

fixture = importlib.import_module("dual-dispatch")
BASE = 0x04000130
RAM = (0x02003000, 0x02003100)


def guest(cpu):
    code = bytearray(fixture.interrupt_program(cpu))
    branch = code.index(struct.pack("<I", 0xe12fff1e))
    struct.pack_into("<I", code, branch, 0xea000000 | ((len(code) - branch - 8) // 4))
    loads = [0xe5d40000, 0xe5d40001, 0xe1d400b0, 0xe5940000,
             0xe5d40006, 0xe5d40007, 0xe1d400b6, 0xe5940004]
    words = [0xe59f4000, 0xe59f3000]
    for i, load in enumerate(loads):
        words.extend([load, 0xe5830000 | (4 * i)])
    words.extend([0xe12fff1e, BASE, RAM[cpu]])
    for i in (0, 1):
        words[i] |= (len(words) - 4) * 4
    return code + struct.pack("<" + "I"*len(words), *words)


def run(binary, out):
    out.mkdir(parents=True, exist_ok=False)
    game = out / "key-reads.nds"
    fixture.cartridge(game, [guest(0), guest(1)])
    token = secrets.token_hex(24)
    ports = [fixture.free_port(), fixture.free_port()]
    with ExitStack() as stack:
        log = stack.enter_context((out/"native.log").open("wb"))
        proc = subprocess.Popen([binary, "--arm9gdb", str(ports[0]), "--arm7gdb", str(ports[1]),
                                 "--disable-sound", game], cwd=out, stdout=log, stderr=log,
                                env=dict(os.environ, EMUCAP_NATIVE_DEBUG_TOKEN=token))
        def stop():
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        stack.callback(stop)
        cpus = [fixture.Stub(p) for p in ports]
        for stub in cpus:
            stack.callback(stub.close)
            assert stub.command("qEmucap,auth:" + token.encode().hex()) == "OK"
        cmd = cpus[0].command
        assert cmd("qEmucap,keysVersion") == "NDK1"

        def step():
            assert cmd("QEmucap,framestep:1").startswith(("T","S"))
            for _ in range(100):
                if "parked" in cmd("qEmucap,haltstate"):
                    return
                time.sleep(.002)
            raise AssertionError("scheduler did not park")

        step()
        state = str(out/"entry.state").encode().hex()
        assert cmd("QEmucap,savestate:"+state)=="OK"
        result = []
        plan = []
        for iteration in range(3):
            if iteration:
                assert cmd("QEmucap,loadstate:"+state)=="OK"
                assert cmd("qEmucap,keysCursor")=="OFF_FENCE"
            step()
            frame = int(cmd("qEmucap,tracePosition").split()[0])
            seq, tick, epoch = map(int, cmd("qEmucap,keysCursor").split())
            assert cmd(f"qEmucap,traceStart:{frame},3,1000").startswith(str(frame)+" ")
            assert cmd(f"qEmucap,keysArm:{frame},{epoch},{seq}") == "OK"
            if plan:
                assert cmd("qEmucap,keysPlan:" + "".join(",".join(map(str,row))+";" for row in plan)) == "OK"
            # GDB's direct MMIO reads must neither consume a replay word nor count as a CPU read.
            for stub in cpus:
                stub.command(f"m{BASE:x},8")
            assert int(cmd("qEmucap,keysCursor").split()[0]) == seq
            step()
            size = cmd("qEmucap,keysFinish")
            if iteration == 2:
                assert size == "TRACE_LOST", size
                break
            assert size == "12", (iteration, size, seq, cmd("qEmucap,keysCursor"), plan)
            flat = list(map(int, cmd("qEmucap,keysPart:0,12").split()))
            rows = [flat[i:i+13] for i in range(0,len(flat),13)]
            dispatch = []
            closed = list(map(int,cmd("qEmucap,traceFinish").split()))
            for cpu in (0,1):
                # Find this frame's rows by requesting the component counts from the global split.
                opening_count = closed[3+2*cpu]
                component = []
                for i in range(closed[-1]):
                    raw = cmd(f"qEmucap,tracePart:{cpu},{i},1")
                    if raw == "BAD_ARGS": break
                    native = struct.unpack("<3Q49I",bytes.fromhex(raw))
                    component.append((cpu,native))
                dispatch.extend(component)
                assert len(component) <= opening_count
            by_global = {r[1]:(cpu,r) for cpu,r in dispatch}
            assert len(by_global) == closed[-1]
            for i,(num,glob,local,ct,cpu,pc,op,addr,w,original,mask,applied,replayed) in enumerate(rows):
                assert num == seq+i and tick <= glob < closed[2]
                lane,dis = by_global[glob]
                assert (lane,dis[0],dis[2],dis[3],dis[4]) == (cpu,local,ct,pc,op)
                assert applied == (plan[i][3] if plan else original) and replayed == bool(plan)
                assert ((original^applied)&~mask)==0
            for cpu in (0,1):
                selected = [row for row in rows if row[4]==cpu]
                assert [(r[7]-BASE,r[8]) for r in selected] == [(0,1),(1,1),(0,2),(0,4)] + ([(6,1),(7,1),(6,2),(4,4)] if cpu else [])
                actual = struct.unpack("<8I",bytes.fromhex(cpus[cpu].command(f"m{RAM[cpu]:x},20")))
                assert list(actual[:len(selected)]) == [r[11] for r in selected]
            result.append(dict(frame=frame,rows=rows,cpu_end=[closed[3],closed[5]]))
            (out/"result.json").write_text(json.dumps(result,indent=2)+"\n")
            plan = [[r[4],r[7],r[8],r[9] ^ r[10]] for r in rows]
            if iteration == 1:
                plan[0][0] ^= 1
            assert cmd("qEmucap,keysClear") == cmd("qEmucap,traceClear") == "OK"
        (out/"result.json").write_text(json.dumps(result,indent=2)+"\n")


if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    args=parser.parse_args()
    run(args.binary.resolve(),args.output.resolve())
