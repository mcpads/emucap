#!/usr/bin/env python3
"""Transfer an ARM driver with SH4 code, inspect its real fetches, and compare guest RAM."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile

from instruction_clock import ROOT, Witness, free_port, write_elf

# MOV r0,#0x100; MOV r1,#0; ADD; CMP; ADDEQ; STR; B ADD.
ARM = [0xe3a00c01, 0xe3a01000, 0xe2811001, 0xe3510003, 0x02822001, 0xe5801000, 0xeafffffa]
GATE = 0x20000


def program():
    ins = []
    refs = []

    def literal(reg, value):
        refs.append((len(ins), reg, value))
        ins.append(0)

    def wait_zero(reg):
        # MOV.L @Rn,R0; TST R0,R0; BT back to the MOV.L.
        ins.extend([0x6002 | reg << 4, 0x2008, 0x89fc])

    literal(1, 0xa0702c00)
    ins.extend([0xe001, 0x2100])  # assert ARMRST
    literal(2, 0x8c000000 + GATE)
    ins.extend([0xe000, 0x2202])  # initialise the guest-owned gate
    wait_zero(2)
    literal(3, 0xa0800000)
    for word in ARM:
        literal(4, word)
        ins.extend([0x2342, 0x7304])
    literal(3, 0xa0800100)
    ins.extend([0xe000, 0x2302, 0x2100])  # clear result, release ARM reset
    wait_zero(3)
    ins.extend([0xe001, 0x2100, 0xaffe, 0x0009])  # park ARM after first guest store
    if len(ins) % 2:
        ins.append(0x0009)
    pool = []
    for index, reg, value in refs:
        offset = (len(ins) * 2 + len(pool) * 4 - ((index * 2 + 4) & ~3)) // 4
        assert 0 <= offset < 256
        ins[index] = 0xd000 | reg << 8 | offset
        pool.append(value)
    return struct.pack(f"<{len(ins)}H{len(pool)}I", *ins, *pool)


def run(args, root):
    elf = root/"driver.elf"
    write_elf(elf, program())
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT),
               EMUCAP_EMU_HOME=str(root/"home"), EMUCAP_FLYCAST_AICA_INTERPRETER="1")
    if args.native:
        env["FLYCAST_APP"] = str(args.native)
    else:
        env.pop("EMUCAP_EMU_HOME", None)
        env.pop("FLYCAST_APP", None)
        env.pop("EMUCAP_FLYCAST_BUILD_HOME", None)
    w = Witness(root, env, args.bin/"emucap-mcp")
    sid = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        sid = w.launch_frozen("dc", elf, freeze_after_attach=True, execution_profile="flycast_aica_interpreter")
        status = w.call("status")
        assert "aica_trace" in status["methods"], status
        if "record_window" in status["methods"]:
            classes = {c["id"] for c in status["recording_capability"]["event_classes"]}
            assert "dreamcast_aica_arm7_instruction" in classes and "dreamcast_sh4_instruction" not in classes, classes

        def trace(action, error=False, **args):
            rev = w.call("status")["capability_revision"]
            return w.call("debug", dict(operation="aica_trace", known_capability_revision=rev,
                                        arguments=dict(action=action, **args)), error=error)

        def step():
            assert w.call("step", dict(unit="frames",count=1))["status"] == "completed"

        def gate():
            w.call("write_memory",dict(memory_type="ram",address=GATE,hex="01000000"))

        # Allow a launched HLE ELF to reach its reset-held gate, then prove it stayed idle.
        step()
        pos = trace("start", capacity=1)
        step()
        idle = trace("finish")
        assert not pos["arm_enabled"] and idle["complete"] and idle["ordinal"]==pos["ordinal"] and idle["tick"]==pos["tick"]
        save = dict(path=str(root/"idle.state"))
        w.call("save_state",save)

        def capture():
            begin = trace("start", capacity=4096)
            gate()
            step()
            end = trace("finish")
            n = end["ordinal"] - begin["ordinal"]
            assert end["complete"] and end["dropped"]==0 and 7<=n==end["retained"]<=4096, end
            rows = []
            for offset in range(0,n,128):
                page = trace("read", epoch=begin["epoch"], first_ordinal=begin["ordinal"], offset=offset, count=min(n-offset,128))
                rows.extend(page["rows"])
            count = 0
            for i,r in enumerate(rows):
                index = i if i<2 else 2+(i-2)%5
                assert r["ordinal"]==begin["ordinal"]+i and r["pc"]==index*4
                assert r["opcode"]==ARM[index] and r["r"][15]==r["pc"]+8
                assert r["condition_passed"]==(index!=4 or r["r"][1]==3)
                assert r["arm_reset"]==begin["arm_resets"]+1
                if index==5: count=r["r"][1]
            assert {r["condition_passed"] for r in rows if r["pc"]==16}=={False,True}
            ticks=[r["tick"] for r in rows]+[end["tick"]]
            assert ticks[0]==begin["tick"] and all(b>=a+6 for a,b in zip(ticks,ticks[1:]))
            memory=w.call("read_memory",dict(memory_type="aica",address=0x100,length=4))["hex"]
            assert int.from_bytes(bytes.fromhex(memory),"little")==count>0
            return rows, dict(begin=begin,end=end,stored=count)

        rows, first = capture()
        w.call("load_state",save)
        assert "unsealed" in json.dumps(trace("read",True,epoch=first["begin"]["epoch"],first_ordinal=first["begin"]["ordinal"],offset=0,count=1))
        again, second = capture()
        assert second["begin"]["epoch"]>first["begin"]["epoch"]
        def normalize(rows):
            return [{**r,"ordinal":i,"tick":r["tick"]-rows[0]["tick"],"arm_reset":0} for i,r in enumerate(rows)]
        assert normalize(rows)==normalize(again)
        w.call("load_state",save)
        trace("start",capacity=1)
        gate()
        step()
        lost=trace("finish")
        assert not lost["complete"] and lost["dropped"]==len(rows)-1
        assert "unsealed" in json.dumps(trace("read",True,epoch=lost["epoch"],first_ordinal=lost["first_ordinal"],offset=0,count=1))
        return dict(server=status["server_build"],host=status.get("emulator_identity"),idle=idle,
                    first=first,restored=second,loss=lost,records=len(rows),
                    trace_sha256=hashlib.sha256(json.dumps(normalize(rows),sort_keys=True).encode()).hexdigest())
    finally:
        if sid and sid.get("launch_id"):
            w.call("stop",dict(launch_id=sid["launch_id"]))
        w.process.close()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin",type=Path,default=ROOT/"target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--output",type=Path,required=True)
    args=p.parse_args()
    args.output.parent.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="dc-aica-",dir="/tmp") as d:
        args.output.write_text(json.dumps(run(args,Path(d)),indent=2)+"\n")
