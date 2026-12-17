#!/usr/bin/env python3
"""Drive the actual single-owner libretro frontend on a generated segmented x86 disk."""
import argparse
import ctypes as C
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

from libretro_fixture import open_game
from processor_clock import ROOT, fixture


def exercise(core_path, out):
    out.mkdir(parents=True, exist_ok=False)
    disk, firmware = fixture(out)
    system = out / 'system'
    system.mkdir()
    firmware.rename(system/'np2kai')
    code_path = out/'guest.bin'
    subprocess.run(['nasm','-f','bin',str(ROOT / "adapters/np2kai/tests/dispatch-fixture.asm"),'-o',str(code_path)],check=True)
    code = code_path.read_bytes()
    image = bytearray(disk.read_bytes())
    image[4096:4096+len(code)] = code
    disk.write_bytes(image)
    so, callbacks, video = open_game(core_path, system, out, disk)
    so.retro_run()
    assert not video and so.emucap_np2_record_version() == 1
    start = (C.c_uint64*4)()
    end = (C.c_uint64*5)()
    so.emucap_np2_record_start.argtypes = [C.c_uint64,C.c_uint32,C.POINTER(C.c_uint64),C.c_uint32]
    def change_mode(mode):
        assert so.emucap_np2_write_memory(0x2fff0,C.c_char_p(bytes([mode])),1) == 1
    def capture(limit=400000):
        assert so.emucap_np2_record_position(start,4)==1
        assert so.emucap_np2_record_start(start[0],limit,start,4)==1
        so.retro_run()
        rc = so.emucap_np2_record_finish(end,5)
        if rc == -2:
            assert so.emucap_np2_record_clear()==1
            return None
        assert rc == 1 and end[0] == start[0]+1 and end[1]==start[1]
        assert end[2]-start[2]==end[4] and len(video)==end[0]
        rows=[]
        last=start[3]
        for offset in range(0,end[4],256):
            count=min(256,end[4]-offset)
            encoded=(C.c_ubyte*(count*200))()
            assert so.emucap_np2_record_part(offset,count,encoded,len(encoded))==count
            for i,row in enumerate(struct.iter_unpack('<2Q40I24s',encoded)):
                absolute,tick,eip,pc=row[:4]
                assert absolute==start[2]+offset+i and last<=tick<=end[3]
                last=tick
                assert pc==(row[23]+eip)&0xffffffff
                length,mask=row[36],row[41]
                assert 0<length<=24 and not mask>>length
                assert all(byte==0 for j,byte in enumerate(row[-1]) if not mask & (1<<j))
                if 0x1fc00<=pc<0x1fc00+len(code):
                    at=pc-0x1fc00
                    for b in range(length):
                        if mask & (1<<b): assert code[at+b]==row[-1][b], (at,b,row)
                    rows.append(row)
        assert so.emucap_np2_record_clear()==1
        return rows
    try:
        so.retro_run()
        for warmup in range(1024):
            so.retro_run()
            if warmup % 8 == 0:
                regs = (C.c_ubyte*128)()
                assert so.emucap_np2_get_regs(regs)
                pc = struct.unpack_from('<I',regs,32)[0] + struct.unpack_from('<I',regs,52)[0]
                if 0x1fc00 <= pc < 0x1fc00+len(code): break
        else: raise AssertionError('guest failed to boot the generated disk')
        rows = capture()
        for _ in range(5):
            rows += capture()
        shown = {}
        def select(tag, rows, condition):
            row = next((r for r in rows if condition(r)),None)
            assert row is not None, (tag, [(hex(r[3]),r[36:42]) for r in rows[:40]])
            shown[tag] = dict(ordinal=row[0],tick=row[1],pc=row[3],cs=row[17],cr0=row[5],
                              operand_width=row[31],address_width=row[32],length=row[36],
                              outcome=row[37],vector=row[38],rep_iterations=row[39],resume=row[40],
                              mask=row[41],bytes=row[-1][:row[36]].hex())
        select('real_sib_disp_imm',rows,lambda r:r[31:33]==(32,32) and r[36]>=11 and r[-1][r[36]-4:r[36]]==bytes.fromhex('12345678'))
        select('skipped_displacement',rows,lambda r:r[-1][0]==0x75 and r[36]==2 and r[41]==1)
        select('rep_budget_yield',rows,lambda r:r[37]==1 and r[39]>1)
        select('guest_fault',rows,lambda r:r[37]==2 and r[38]==6 and r[-1][:2]==b'\x0f\x0b')
        select('rep_resume',rows,lambda r:r[40]==1)
        assert capture(1) is None
        size = so.retro_serialize_size()
        state = (C.c_ubyte*size)()
        assert so.retro_serialize(state,size)
        so.retro_run()
        before = capture()
        old_tick = start[3]
        old_epoch = end[1]
        before_span = end[3]-old_tick
        assert so.retro_unserialize(state,size)
        assert so.emucap_np2_record_position(start,4)==0
        so.retro_run()
        restored = capture()
        assert end[1] != old_epoch and end[3]-start[3]==before_span
        assert before and [(r[1]-old_tick,r[2:]) for r in before] == [
            (r[1]-start[3],r[2:]) for r in restored]
        replay = dict(rows=len(before), tick_span=before_span)
        change_mode(2)
        assert so.emucap_np2_record_position(start,4)==0
        so.retro_run()
        sleep=[]
        for _ in range(12):
            sleep.extend(capture())
        select('hlt_once',sleep,lambda r:r[-1][0]==0xf4)
        assert sum(r[-1][0]==0xf4 for r in sleep)==1 and capture()==[] and end[4]==0
        assert so.retro_unserialize(state,size)
        assert so.emucap_np2_record_position(start,4)==0
        so.retro_run()
        change_mode(1)
        assert so.emucap_np2_record_position(start,4)==0
        so.retro_run()
        protected=[]
        for _ in range(5): protected.extend(capture())
        select('protected_sib_disp_imm',protected,lambda r:r[17]==8 and r[5]&1 and r[29:33]==(32,32,32,32) and r[-1][r[36]-4:r[36]]==bytes.fromhex('21436587'))
        (out/'result.json').write_text(json.dumps(dict(sha256=hashlib.sha256(core_path.read_bytes()).hexdigest(),
            media_sha256=hashlib.sha256(image).hexdigest(),last_fence=list(end),restored_interval=replay,observed=shown),indent=2)+'\n')
    finally:
        so.retro_unload_game()
        so.retro_deinit()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--core',required=True,type=Path)
    parser.add_argument('--output',required=True,type=Path)
    a=parser.parse_args()
    exercise(a.core.resolve(),a.output.resolve())
