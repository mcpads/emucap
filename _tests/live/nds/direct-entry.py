#!/usr/bin/env python3
"""Verify the armed first interval before either interpreter consumes its prefetched opcode."""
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

fixture = importlib.import_module('dual-dispatch')


def verify(binary, out, edit):
    out.mkdir(parents=True, exist_ok=False)
    rom = out / 'entries.nds'
    base = [0x02000000, 0x03800000]
    programs = [fixture.interrupt_program(i) for i in range(2)]
    fixture.cartridge(rom, programs)
    token = secrets.token_hex(24)
    ports = [fixture.free_port(),fixture.free_port()]
    with ExitStack() as stack:
        log = stack.enter_context((out/'native.log').open('wb'))
        proc = subprocess.Popen([str(binary),'--arm9gdb',str(ports[0]),'--arm7gdb',str(ports[1]),
            '--disable-sound',str(rom)],cwd=out,stdout=log,stderr=log,
            env=dict(os.environ,EMUCAP_NDS_DIRECT_ENTRY='1',EMUCAP_NATIVE_DEBUG_TOKEN=token))
        def stop():
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        stack.callback(stop)
        stubs = [fixture.Stub(p) for p in ports]
        for stub in stubs:
            stack.callback(stub.close)
            assert stub.command('qEmucap,auth:'+token.encode().hex()) == 'OK'
        stub = stubs[0]
        for _ in range(200):
            state=stub.command('qEmucap,haltstate')
            if 'parked' in state:
                break
            time.sleep(.01)
        assert 'parked' in state, state
        initial = list(map(int,stub.command('qEmucap,entryPosition').split()))
        assert initial[0]==initial[2]==initial[3]==initial[5]==0 and initial[1]>0
        for cpu in range(2):
            assert initial[7+3*cpu:10+3*cpu] == [base[cpu],struct.unpack_from('<I',programs[cpu])[0],4]
        if edit:
            # Changing a byte, even to its existing value, consumes a pristine start.
            assert stubs[1].command(f'M{base[1]:x},1:{programs[1][:1].hex()}') in ('','OK')
            assert stub.command('qEmucap,entryPosition') == stub.command('qEmucap,entryStart') == 'OFF_ENTRY'
            return
        assert stub.command('qEmucap,tracePosition') == 'OFF_FENCE'
        assert list(map(int,stub.command('qEmucap,entryStart').split())) == initial[:7]
        assert stub.command('qEmucap,entryStart') == 'OFF_ENTRY'
        assert stub.command('QEmucap,framestep:1').startswith(('T','S'))
        end = list(map(int,stub.command('qEmucap,traceFinish').split()))
        assert end[0] == 1 and end[1] == initial[1] and end[2] == end[3]+end[5] == end[-1]
        rows=[]
        for cpu in range(2):
            count=end[3+cpu*2]
            data=bytes.fromhex(stub.command(f'qEmucap,tracePart:{cpu},0,{count}'))
            actual=list(struct.iter_unpack('<3Q49I',data))
            assert actual[0][3:6]==tuple(initial[7+cpu*3:10+cpu*3])
            assert [r[0] for r in actual]==list(range(count))
            rows.extend(r[1] for r in actual)
        assert sorted(rows)==list(range(end[2]))
        assert stub.command('qEmucap,traceClear')=='OK'
        assert stub.command('QEmucap,reset')=='OK'
        assert stub.command('qEmucap,entryPosition')=='OFF_ENTRY'
        (out/'result.json').write_text(json.dumps(dict(opening=initial,closing=end),indent=2)+'\n')


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',required=True,type=Path)
    parser.add_argument('--output',required=True,type=Path)
    args=parser.parse_args()
    for edit in (False,True):
        verify(args.binary.resolve(),args.output.resolve()/('edited' if edit else 'captured'),edit)
