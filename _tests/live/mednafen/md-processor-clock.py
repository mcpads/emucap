#!/usr/bin/env python3
"""Opt-in native MD clock witness using an original tiny MC68000 fixture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live/mesen2'))
from support import McpProcess


def fixture(path, interrupt=False):
    rom = bytearray(0x10000)
    def long(offset, value): struct.pack_into('>I', rom, offset, value)
    long(0, 0xff8000); long(4, 0x200); long(32 * 4, 0x300)
    # SEGA header and valid ROM/RAM bounds.
    rom[0x100:0x110] = b'SEGA MEGA DRIVE '
    rom[0x110:0x140] = b'EMUCAP CLOCK WITNESS'.ljust(48)
    rom[0x150:0x180] = b'EMUCAP CLOCK WITNESS'.ljust(48)
    long(0x1a0, 0); long(0x1a4, len(rom)-1)
    long(0x1a8, 0xff0000); long(0x1ac, 0xffffff)
    rom[0x1f0:0x1f3] = b'JUE'
    # NOP; MOVEQ #1,D0; ADDQ.L #1,D0; TRAP #0; NOP; BRA.S -2.
    rom[0x200:0x20c] = bytes.fromhex('4e71 7001 5280 4e40 4e71 60fe')
    rom[0x300:0x302] = bytes.fromhex('4e73')  # RTE
    if interrupt:
        long(30 * 4, 0x300)
        # Enable VBlank IRQ, lower the CPU mask, STOP until IRQ, then repeat STOP.
        code = bytes.fromhex('33fc 8174 00c0 0004 46fc 2000 4e72 2000 60fa')
        rom[0x200:0x200+len(code)] = code
    struct.pack_into('>H', rom, 0x18e, sum(struct.unpack('>'+'H'*((len(rom)-0x200)//2), rom[0x200:])) & 0xffff)
    path.write_bytes(rom)


def run(binary, out, rom, interrupt=False):
    out.mkdir()
    listener = socket.socket(); listener.bind(('127.0.0.1', 0))
    port = listener.getsockname()[1]; listener.close(); home = out/'home'; launch_id = None
    rows = []
    env = dict(os.environ, EMUCAP_EMU_HOME=str(home), EMUCAP_START_FROZEN='1',
               EMUCAP_HEADLESS='1', MEDNAFEN_SOUND='0', EMUCAP_POST_CONNECT_GRACE='0',
               MEDNAFEN_BIN=str(binary), EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT),
               EMUCAP_SESSION_ID='md-clock-witness', EMUCAP_EXECUTION_PROFILE='repeatable',
               EMUCAP_REPEATABLE_PROFILE_ID='mednafen_md_repeatable',
               EMUCAP_REPEATABLE_CONDITIONS_SHA256=hashlib.sha256((ROOT/'adapters/mednafen/md-repeatable-profile.json').read_bytes()).hexdigest())
    mcp = McpProcess(ROOT/'target/release/emucap-mcp',env,out/'mcp.log')
    def call(method, params=None):
        params = dict(params or {})
        if method == 'execution_speed':
            revision=mcp.tool('debug',{'operation':'describe'})['capability_revision']
            result=mcp.tool('debug',dict(operation=method,known_capability_revision=revision,arguments=params))
        elif method in ('step','step_instructions'):
            result=mcp.tool('step',dict(unit='frames' if method=='step' else 'instructions',count=params.get('frames',params.get('count'))))
        else:
            if method=='set_breakpoint': params['memory_type']='cpu'
            result=mcp.tool(method,params)
        rows.append(dict(method=method, params=params, result=result))
        # Append compact evidence, avoiding quadratic rewrites for bulk captures.
        with (out/'requests.jsonl').open('a') as f: f.write(json.dumps(rows[-1])+'\n')
        return result
    def state(): return call('get_state')['processor_observation']
    try:
        mcp.initialize(); call('bootstrap')
        launched=call('launch',dict(system='md',content_path=str(rom),name='md-clock-witness',
            display=False,sound=False,start_frozen=True,execution_profile='repeatable'))
        launch_id=launched['launch_id']; hello=launched
        # First discovery must work before any explicit status primes the server cache.
        call('execution_speed', {'mode':'unlimited'})
        status = call('status'); assert status['processor_clock_capability']['domain'] == 'md.m68k_clock'
        if interrupt:
            call('step', {'frames':3})
            observed = state()
            assert observed['clock']['interrupts'] >= 2, observed
            assert observed['clock']['idle_clocks'] > 0, observed
            assert observed['clock']['exceptions'] == 0, observed
            (out/'result.json').write_text(json.dumps(dict(passed=True, observation=observed), indent=2))
            return observed
        bp = call('set_breakpoint', {'kind':'exec','start':0x200,'end':0x200,'pause_on_hit':True})
        call('step', {'frames':1}); a=state()
        assert a['boundary'] == 'cpu_callback' and a['clock']['valid'], a
        hit = call('poll_events')['events'][0]
        assert hit['processor_observation'] == a, (hit, a)
        call('clear_breakpoint', {'id':bp['id']})
        # Arm unused RAM access matching: MD now speculatively steps its debug clone.
        call('set_breakpoint', {'kind':'write','start':0xff0000,'end':0xff0001,'pause_on_hit':False})
        saved = out/'entry.mcs'; call('save_state', {'path':str(saved)})
        assert state() == a
        projections=[]
        for expected in (4,4,8):
            call('step_instructions', {'count':1}); b=state()
            assert b['clock']['value']-a['clock']['value'] == expected, (a,b,expected)
            projections.append(b['clock']); a=b
        call('step_instructions', {'count':1}); b=state()
        assert b['clock']['exceptions'] == a['clock']['exceptions']+1, (a,b)
        assert b['clock']['interrupts'] == a['clock']['interrupts']
        projections.append(b['clock'])
        call('load_state', {'path':str(saved)}); restored=state()
        assert restored['clock_epoch'] > b['clock_epoch']
        assert restored['clock']['exceptions'] == 0
        # All starts in a window, captured without a pause per instruction.
        call('set_breakpoint', {'kind':'exec','start':0,'end':0xffff,'pause_on_hit':False})
        call('step', {'frames':1}); events=call('poll_events')
        assert events['dropped'] > 0 and len(events['events']) == 4096, (events.keys(),events.get('dropped'))
        clocks=[e['processor_observation']['clock']['value'] for e in events['events']]
        assert clocks == sorted(clocks) and clocks[0] < clocks[-1]
        trap=[e for e in events['events'] if e['pc']==0x300][0]
        assert trap['processor_observation']['clock']['exceptions'] == 1
        assert call('poll_events') == {'events':[], 'dropped':0}
        call('clear_all_breakpoints')
        before=state(); call('step', {'frames':2}); after=state()
        assert after['clock_epoch']==before['clock_epoch']
        assert after['clock']['value']>before['clock']['value']+100000
        batch=call('read_memory_batch', {'ranges':[{'memory_type':'ram','address':0,'length':4}]})
        assert batch['boundary']['clocks'][1] == after['clock']
        call('reset'); reset=state(); assert reset['clock_epoch']>after['clock_epoch']
        (out/'result.json').write_text(json.dumps(dict(passed=True, projections=projections,
            overflow_dropped=events['dropped'], binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), hello=hello), indent=2))
        return projections
    finally:
        try:
            if launch_id: call('stop',{'launch_id':launch_id})
        finally: mcp.close()



def main():
    p=argparse.ArgumentParser(); p.add_argument('--binary',type=Path,default=ROOT/'adapters/mednafen/work/mednafen/src/mednafen'); p.add_argument('--output',type=Path,required=True); args=p.parse_args()
    out=args.output.resolve(); out.mkdir(parents=True,exist_ok=False)
    rom=out/'clock.bin'; fixture(rom)
    a=run(args.binary.resolve(),out/'launch-a',rom)
    b=run(args.binary.resolve(),out/'launch-b',rom)
    assert a==b, (a,b)
    irq_rom=out/'interrupt.bin'; fixture(irq_rom, interrupt=True)
    run(args.binary.resolve(),out/'interrupt',irq_rom, interrupt=True)
    (out/'result.json').write_text(json.dumps(dict(passed=True,repeatable_clock_projection=a),indent=2))

if __name__=='__main__': main()
