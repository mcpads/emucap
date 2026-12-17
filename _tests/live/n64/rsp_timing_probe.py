#!/usr/bin/env python3
"""Build a bootable RSP task timing probe; decode its big-endian RDRAM report."""
import argparse
import hashlib
import json
import struct
from pathlib import Path

from joybus_recording import crc

IPL3 = "61e88238552c356c23d19409fe5570ee6910419586bc6fc740f638f761adc46e"
ENTRY = 0x800F1800
REPORT = 0x003E0000
MAGIC = 0x52535054  # RSPT; committed after all rows.
REPEATS = 8
ITERATIONS = 64
NOP = 0
BREAK = 13
ADD = 0x24840001  # ADDIU r4,r4,1
VADD = 0x4A0108D0  # VADD v3,v1,v1
# VXOR clears v2; VADD also clears inherited VCO before any measured vector result.
PREFIX = [0x24010012, 0x48810800, 0x4A0210AC, VADD, 0x24040000]
SUFFIX = [NOP]*8 + [0x48021800, NOP, NOP, 0xAC040000, 0xAC020004, BREAK]
CASES = [
    ("parked_poll", [], (0,0)),
    ("break_only", [BREAK], (0,0)),
    ("scalar_chain", [0x24040000]+[ADD]*ITERATIONS+[0xAC040000,BREAK], (ITERATIONS,0)),
    ("scalar_vector_interleaved", PREFIX+[ADD,VADD]*ITERATIONS+SUFFIX, (ITERATIONS,36)),
    ("scalar_vector_grouped", PREFIX+[ADD]*ITERATIONS+[VADD]*ITERATIONS+SUFFIX, (ITERATIONS,36)),
]
HEADER_WORDS, ROW_WORDS = 4, 7
SIZE = 4*(HEADER_WORDS + len(CASES)*REPEATS*ROW_WORDS)


def load(reg, value):
    return [0x3c000000 | reg<<16 | (value>>16), 0x34000000 | reg<<21 | reg<<16 | (value&0xffff)]


def store(src, base, offset):
    return 0xac000000 | base<<21 | src<<16 | offset


def guest_layout():
    # KSEG1 MMIO and report. Mask CPU interrupts before measuring SP.
    code = [0x40086000,NOP,NOP,0x00084042,0x00084040,0x40886000,NOP,NOP,NOP]
    for reg, value in [(8,0xa4000000),(9,0xa4040000),(10,0xa4080000),(11,0xa0000000|REPORT)]:
        code += load(reg,value)
    code += [store(0,11,0),store(0,8,0xfc0)]  # generic LLE task
    calls = []
    offset = 16
    for index, (_, micro, _) in enumerate(CASES):
        for i, word in enumerate(micro):
            code += load(12,word)+[store(12,8,0x1000+i*4)]
        for trial in range(REPEATS):
            code += [store(0,8,0),store(0,8,4),store(0,10,0),0x240c010d if micro else 0x240c0000,0x240d0000,0x0000000f]
            calls.append(len(code))
            code += [NOP,NOP]  # JAL shared measurement routine, NOP delay slot
            code += load(12,(index<<16)|trial)+[store(12,11,offset),store(16,11,offset+4),
                   store(17,11,offset+8),store(13,11,offset+12),store(14,11,offset+16)]
            code += [0x8d0c0000,0x8d0d0004,store(12,11,offset+20),store(13,11,offset+24)]
            offset += ROW_WORDS*4
    for off,word in [(4,1),(8,len(CASES)*REPEATS),(12,ROW_WORDS)]:
        code += load(12,word)+[store(12,11,off)]
    code += [0x0000000f]+load(12,MAGIC)+[store(12,11,0),0x0000000f,0x1000ffff,NOP]
    stop_pc = ENTRY+(len(code)-2)*4
    target = ENTRY+len(code)*4
    for call in calls:
        code[call] = 0x0c000000 | ((target>>2)&0x03ffffff)
    # Use the same cached CPU instructions and polling loop in every active trial.
    # r12=0 skips the command in the parked control. 0x10d arms BREAK interrupt,
    # clears its old pending bit and deasserts HALT/BROKE. CPU interrupts stay masked.
    code += [0x40104800,NOP,NOP,0x11800002,NOP,store(12,9,16)]
    code += [0x8d2e0010,0x25ad0001,0x31cf0001,0x11e0fffc,NOP]
    code += [0x40114800,NOP,NOP,0x03e00008,NOP]
    call_sites = [ENTRY + 4 * word for word in calls]
    return struct.pack(f">{len(code)}I", *code), stop_pc, call_sites


def guest():
    program, stop_pc, _ = guest_layout()
    return program, stop_pc


def build(template, output):
    with template.open("rb") as file:
        prefix = bytearray(file.read(0x1000))
    if prefix[:4] == bytes.fromhex("37804012"):
        prefix[::2],prefix[1::2] = prefix[1::2],prefix[::2]
    if prefix[:4]!=bytes.fromhex("80371240") or hashlib.sha256(prefix[0x40:]).hexdigest()!=IPL3:
        raise ValueError("expected the verified CIC-6102-compatible IPL3 in z64 or v64 byte order")
    image=bytearray(0x200000)
    image[:0x1000]=prefix
    image[8:12]=struct.pack(">I",ENTRY)
    image[0x20:0x34]=b"EMUCAP RSP TIMING".ljust(20)
    program,_=guest()
    image[0x1000:0x1000+len(program)]=program
    image[16:24]=crc(image)
    with output.open("xb") as file:
        file.write(image)
    return hashlib.sha256(image).hexdigest()


def decode(data):
    if len(data)!=SIZE or struct.unpack_from(">4I",data)!=(MAGIC,1,len(CASES)*REPEATS,ROW_WORDS):
        raise ValueError("incomplete or unsupported probe report")
    rows=struct.iter_unpack(">7I",data[16:])
    cases={}
    previous_end=None
    for index,(name,micro,signature) in enumerate(CASES):
        samples=[]
        for trial in range(REPEATS):
            key,start,end,polls,status,a,b=next(rows)
            elapsed=(end-start)&0xffffffff
            if key!=(index<<16)|trial or not 0<elapsed<0x80000000 or not polls or not(status&1) or (micro and not status&2) or (a,b)!=signature:
                raise ValueError(f"invalid report for {name} trial {trial}")
            if previous_end is not None and (start-previous_end)&0xffffffff >= 0x80000000:
                raise ValueError(f"regressing R4300 Count before {name} trial {trial}")
            previous_end=end
            samples.append(dict(start_count=start,end_count=end,elapsed_count=elapsed,polls=polls,sp_status=status))
        cases[name]=dict(rsp_instructions_per_run=len(micro),guest_signature=signature,trials=samples)
    return dict(coordinate="R4300 CP0 Count surrounding the SP command and first observed HALT",cases=cases)


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    subs=p.add_subparsers(dest="cmd",required=True)
    g=subs.add_parser("build");g.add_argument("template",type=Path);g.add_argument("rom",type=Path)
    r=subs.add_parser("decode");r.add_argument("dump",type=Path)
    a=p.parse_args()
    if a.cmd=="build":print(build(a.template,a.rom))
    else:print(json.dumps(decode(a.dump.read_bytes()),indent=2))
