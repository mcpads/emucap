#!/usr/bin/env python3
"""Check actual DMA completion, IF acknowledgment and exclusive CPU acceptance."""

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


def run(binary, folder, mode):
    folder.mkdir()
    rom = folder / "ram.nds"
    make(rom, irq_mode=mode)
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

        assert cmd("qEmucap,dmaIrqVersion") == "NDIRQ1"
        frame()
        pos=numbers("tracePosition")
        epoch,seq=numbers("dmaIrqCursor")
        assert numbers(f"dmaIrqStart:{pos[0]},100000,4096")==pos+[seq]
        frame()
        close=numbers("traceFinish")
        _,end=numbers("dmaIrqCursor")
        assert numbers("dmaIrqFinish")==[epoch,seq,end]
        flat=numbers(f"dmaIrqRead:{epoch},{seq},{end-seq}") if end>seq else []
        rows=[flat[i:i+20] for i in range(0,len(flat),20)]
        assert len(rows)==end-seq
        ins=[]
        for cpu in range(2):
            count=close[3+cpu*2]-pos[3+cpu*2]
            for offset in range(0,count,256):
                data=bytes.fromhex(cmd(f"qEmucap,tracePart:{cpu},{offset},{min(256,count-offset)}"))
                ins.extend((c[1],cpu,c[2],c[3],c[4]) for c in struct.iter_unpack("<3Q49I",data))
        stop=[r for r in rows if r[6]==0]
        linked=[r for r in rows if r[6]==2 and r[13]]
        assert len(stop)==(0 if mode=="disabled" else 2), (mode,stop)
        assert len(linked)==(2 if mode=="enabled" else 0), (mode,rows)
        for cpu,channel,width,src,dst,vals in channels():
            word=1<<(8+channel)
            if mode!="disabled":
                r=next(x for x in stop if x[5]==cpu)
                assert r[7]==channel and bool(r[8])==(mode!="irq_off")
                assert r[10]==r[9]|(word if r[8] else 0)
                assert (r[11]&word!=0)==(mode!="ie_masked")
                assert r[12]==(0 if mode=="ime_off" else 1)
            if mode=="enabled":
                a=next(x for x in linked if x[5]==cpu)
                assert a[13]==r[0]+1 and (a[9]&a[11])==word
                assert a[4]>=r[4] and a[1]>=r[1]
                actual=min(x for x in ins if x[1]==cpu and x[0]>=a[1])
                assert actual[2:]==(a[14],a[15],a[16]), (mode,cpu,actual,a)
        assert cmd("qEmucap,traceClear")=="OK"
        if mode=="enabled":
            pos=numbers("tracePosition")
            assert numbers(f"dmaIrqStart:{pos[0]},100000,1")[:7]==pos
            frame()
            assert cmd("qEmucap,dmaIrqFinish")==cmd("qEmucap,traceFinish")=="TRACE_LOST"
        return rows


if __name__ == "__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",required=True,type=Path)
    p.add_argument("--output",required=True,type=Path)
    args=p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        result={m:run(args.binary.resolve(),Path(tmp)/m,m) for m in
                ("enabled","irq_off","ie_masked","ime_off","disabled")}
    args.output.write_text(json.dumps(result,indent=2)+"\n")
