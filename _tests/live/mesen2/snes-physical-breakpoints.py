#!/usr/bin/env python3
"""Exercise native WRAM callback filtering and offset output with a synthetic ROM."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess

from support import ROOT, McpProcess, default_binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    here = Path(__file__).resolve().parent
    header = (here / 'snes-dma-observation.asm').read_text().split('.SECTION "program" FORCE')[0]
    assembly = header + '''
.SECTION "program" FORCE
Reset:
  sei
  sep #$20
Loop:
  lda #$42
  sta.l $7f2200
  lda #$11
  sta.l $7e0100
  lda #$22
  sta.l $000100
  lda #$33
  sta.l $800100
  bra Loop
EmptyHandler:
  rti
.ENDS
'''
    (out / 'fixture.asm').write_text(assembly)
    (out / 'fixture.link').write_text('[objects]\nfixture.o\n')
    subprocess.run(['wla-65816', '-o', 'fixture.o', 'fixture.asm'], cwd=out, check=True)
    subprocess.run(['wlalink', 'fixture.link', 'fixture.sfc'], cwd=out, check=True)
    port_socket = socket.socket()
    port_socket.bind(('127.0.0.1', 0)); port = port_socket.getsockname()[1]; port_socket.close()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / 'home'), MESEN_BIN=str(default_binary()),
        EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='physical-wram-witness')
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
            name='physical-wram-witness', display=False, start_frozen=True))
        launch_id = launch['launch_id']
        status = call('status')
        advertised = {r['memory_type']: r['size'] for r in status['memory_regions']}
        before = call('get_state')
        for name, size in [('spcMemory', 0x10000), ('spcRam', 0x10000), ('spcDspRegisters', 0x80)]:
            assert advertised[name] == size
            for address in [0, size - 1]:
                assert len(call('read_memory', dict(memory_type=name, address=address, length=1))['hex']) == 2
            try:
                call('read_memory', dict(memory_type=name, address=size-1, length=2))
            except RuntimeError as error:
                assert 'exceeds region size' in str(error), str(error)
            else:
                raise AssertionError('out-of-bounds auxiliary read accepted')
            if name == 'spcDspRegisters':
                try:
                    call('set_breakpoint', dict(kind='write', memory_type=name, start=0))
                except RuntimeError as error:
                    assert 'unsupported' in str(error), str(error)
                else:
                    raise AssertionError('auxiliary breakpoint incorrectly routed to main CPU')
        assert call('get_state') == before, 'memory observation advanced or mutated the machine'
        call('set_breakpoint', dict(kind='write', memory_type='snesWorkRam', start=0x12200, pause_on_hit=False))
        call('set_breakpoint', dict(kind='write', memory_type='snesWorkRam', start=0x100, pause_on_hit=False))
        call('step_instructions', {'count': 40})
        events = call('poll_events').get('events', [])
        hits = [x for x in events if x.get('type') == 'breakpoint_hit']
        observed = {(x['address'], x['value']) for x in hits}
        expected = {(0x12200,0x42),(0x100,0x11),(0x100,0x22),(0x100,0x33)}
        assert expected <= observed, (observed, events)
        call('clear_all_breakpoints')
        call('step_instructions', {'count': 40})
        assert not [x for x in call('poll_events').get('events', []) if x.get('type') == 'breakpoint_hit']
        # A stopping physical callback also interrupts execution at the matching access.
        call('set_breakpoint', dict(kind='write', memory_type='snesWorkRam', start=0x12200, pause_on_hit=True))
        call('step_instructions', {'count': 40})
        assert call('status')['state'] == 'frozen'
        assert any(x.get('address') == 0x12200 for x in call('poll_events').get('events', []))
        hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in
            [default_binary(), ROOT / 'adapters/mesen2/emucap-core.lua', ROOT / 'adapters/mesen2/emucap-snes.lua', out / 'fixture.sfc']}
        (out / 'result.json').write_text(json.dumps({'passed': True, 'hashes': hashes,
            'observed': sorted(observed)}, indent=2))
        print('Physical WRAM native matching, aliases, clear and halt passed')
    finally:
        try:
            if launch_id: call('stop', {'launch_id': launch_id})
        finally:
            mcp.close()


if __name__ == '__main__':
    main()
