#!/usr/bin/env python3
"""Exercise SPC700 native decode, progress, memory domains and halt safety."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess

from support import ROOT, McpProcess, default_binary
from snes_spc_fixture import build_fixture


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, default=default_binary())
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    build_fixture(out)
    port_socket = socket.socket()
    port_socket.bind(('127.0.0.1', 0)); port = port_socket.getsockname()[1]; port_socket.close()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / 'home'), MESEN_BIN=str(args.binary.resolve()),
        EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='spc-debug-witness')
    mcp = McpProcess(ROOT / 'target/release/emucap-mcp', env, out / 'mcp.log')
    launch_id = None
    rows = []
    def call(method, params=None):
        if method == 'set_breakpoint': params = {**params, 'end': params['start']}
        if method == 'step_instructions':
            result = mcp.tool('step', {'unit': 'instructions', **params})
        else:
            result = mcp.tool(method, params or {})
        rows.append(dict(method=method, params=params, result=result))
        (out / 'requests.json').write_text(json.dumps(rows, indent=2))
        return result
    try:
        mcp.initialize()
        call('bootstrap')
        launch = call('launch', dict(content_path=str(out / 'fixture.sfc'), system='snes',
            name='spc-debug-witness', display=False, start_frozen=True))
        launch_id = launch['launch_id']
        status = call('status')
        assert any(t['id']=='spc700' for t in status['cpu_targets']), status['cpu_targets']
        call('set_breakpoint', dict(kind='exec',memory_type='spcMemory',start=0x400,pause_on_hit=True))
        stopped = call('step', {'unit':'frames','count':10})
        assert stopped['status']=='interrupted', stopped
        hits = call('poll_events')['events']
        hit = next(e for e in hits if e.get('type')=='breakpoint_hit')
        assert hit['cpu']=='spc700' and hit['pc']==0x400 and hit['address']==0x400, hit
        first = hit['processor_observation']
        assert first['cpu'] == 'spc700' and first['pc'] == 0x400
        assert first['clock']['domain'] == status['processor_clock_capability']['cpu_domains']['spc700']
        assert first['clock']['domain'] == 'snes.spc700_cycle' and first['clock']['valid']
        assert first['runtime_generation'] == launch_id
        mapped = hit['execution_mapping']
        assert mapped['memory_type'] == 'spcRam' and mapped['offset'] == 0x400
        call('clear_all_breakpoints')
        # Record the following SPC instructions at their native start, before the halt is serviced.
        for pc in (0x402, 0x405, 0x407):
            for kind in ('exec', 'opcode_fetch'):
                call('set_breakpoint', dict(kind=kind, memory_type='spcMemory', start=pc, pause_on_hit=False))
        call('set_breakpoint', dict(kind='operand_fetch', memory_type='spcMemory', start=0x403, pause_on_hit=False))
        decoded = call('disassemble', dict(cpu='spc',address=0x400,count=6))
        assert [row['bytes'] for row in decoded] == ['E8 11','8F 0C F2','C4 F3','AB 20','E4 F3','2F FA'], decoded
        assert [row['addr'] for row in decoded] == ['0x0400','0x0402','0x0405','0x0407','0x0409','0x040B'], decoded
        (out/'decode.json').write_text(json.dumps(decoded,indent=2))
        before = call('get_state', {'groups':['spc']})
        assert before['state']['spc.pc']==0x402, before['state']['spc.pc']
        advanced = call('step', dict(unit='instructions',count=3,cpu='spc700'))
        assert advanced['status']=='completed' and advanced['count']==3, advanced
        state = call('get_state', {'groups':['spc']})
        assert state['state']['spc.pc']==0x409, state['state']['spc.pc']
        batch = call('poll_events')
        assert batch['dropped'] == 0
        subsequent = [e['processor_observation'] for e in batch['events'] if e.get('kind') == 'exec']
        reads = [e['fetch'] for e in batch['events'] if e.get('fetch')]
        assert [(f['address'], f['value']) for f in reads] == [
            (0x402, 0x8f), (0x403, 0x0c), (0x405, 0xc4), (0x407, 0xab)], reads
        assert all(f['width_bytes'] == 1 and f['mapping']['memory_type'] == 'spcRam' for f in reads)
        assert [o['pc'] for o in subsequent] == [0x402, 0x405, 0x407], subsequent
        for a,b in zip([first, *subsequent], subsequent):
            assert a['clock_epoch'] == b['clock_epoch'] and a['debugger_generation'] == b['debugger_generation']
            assert a['instruction_ordinal'] + 1 == b['instruction_ordinal']
            assert a['clock']['value'] < b['clock']['value'] and a['master_clock'] <= b['master_clock']
        call('clear_all_breakpoints')
        assert call('read_memory', dict(memory_type='spcDspRegisters',address=0xc,length=1))['hex']=='11'
        try:
            call('save_state', {'path': str(out/'unsafe.mss'), 'snapshot_key': 'spc-unsafe'})
        except RuntimeError as error:
            assert 'unsafe_halt' in str(error), str(error)
        else:
            raise AssertionError('SPC halt acquired main-CPU snapshot eligibility')
        assert not (out/'unsafe.mss').exists()
        call('set_breakpoint', dict(kind='read',memory_type='spcMemory',start=0xf3,pause_on_hit=True))
        result = call('step', dict(unit='instructions',count=10,cpu='spc'))
        assert result['status']=='interrupted', result
        events = call('poll_events')['events']
        assert any(e.get('address')==0xf3 and e.get('pc')==0x409 and e.get('cpu')=='spc700'
            and e.get('kind')=='read' for e in events), events
        call('clear_all_breakpoints')
        call('set_breakpoint', dict(kind='write',memory_type='spcRam',start=0x20,pause_on_hit=True))
        interrupted = call('step', dict(unit='instructions',count=10,cpu='spc'))
        assert interrupted['status']=='interrupted', interrupted
        hits = call('poll_events')['events']
        assert any(e.get('memory_type')=='spcRam' and e.get('address')==0x20
            and e.get('cpu')=='spc700' and e.get('pc')==0x407 for e in hits), hits
        call('clear_all_breakpoints')
        call('set_breakpoint', dict(kind='write',memory_type='spcMemory',start=0xf3,pause_on_hit=True))
        # Restart the upload through reset to observe an actual DSP-port access.
        call('reset')
        call('pause')
        call('step', dict(unit='frames',count=10))
        hits = call('poll_events')['events']
        assert any(e.get('address')==0xf3 and e.get('cpu')=='spc700' and e.get('value')==0x11 and e.get('pc')==0x405 for e in hits), hits
        call('clear_all_breakpoints')
        # DSP echo performs real ARAM traffic, independently of SPC instructions.
        call('write_memory', dict(memory_type='spcRam',address=0x1000,hex='aabbccdd'))
        for address, value in [(0x6d,'10'),(0x7d,'01'),(0x0d,'00'),(0x6c,'00')]:
            call('write_memory', dict(memory_type='spcDspRegisters',address=address,hex=value))
        for kind in ['read','write']:
            call('set_breakpoint', dict(kind=kind,memory_type='spcRam',start=0x1000,pause_on_hit=False))
        call('step',dict(unit='frames',count=4))
        assert call('read_memory', dict(memory_type='spcRam',address=0x1000,length=4))['hex']=='00000000'
        assert not [e for e in call('poll_events')['events'] if e.get('type')=='breakpoint_hit']
        call('clear_all_breakpoints')
        # The bus retains its IPL overlay while raw ARAM exposes the backing bytes.
        ipl = call('read_memory',dict(memory_type='spcMemory',address=0xffc0,length=1))['hex']
        marker = 'aa' if ipl != 'aa' else 'bb'
        call('write_memory',dict(memory_type='spcRam',address=0xffc0,hex=marker))
        assert call('read_memory',dict(memory_type='spcRam',address=0xffc0,length=1))['hex']==marker
        assert call('read_memory',dict(memory_type='spcMemory',address=0xffc0,length=1))['hex']==ipl
        observed = ['spc_exec_clock', 'spc_opcode_operand_fetch', 'spc_aram_mapping', 'native_spc_step', 'spc_exec', 'aram_write', 'dsp_port_read', 'dsp_port_write', 'dsp_traffic_excluded', 'ipl_overlay', 'unsafe_snapshot_rejected']
        hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in
            [args.binary, ROOT / 'adapters/mesen2/emucap-core.lua', ROOT / 'adapters/mesen2/emucap-snes.lua', ROOT / 'adapters/mesen2/emucap_cpu_targets.lua', out / 'fixture.sfc']}
        (out / 'result.json').write_text(json.dumps({'passed': True, 'hashes': hashes,
            'observed': sorted(observed)}, indent=2))
        print('SPC700 native decode, step, breakpoints and safe-save exclusion passed')
    finally:
        try:
            if launch_id: call('stop', {'launch_id': launch_id})
        finally:
            mcp.close()


if __name__ == '__main__':
    main()
