#!/usr/bin/env python3
"""Verify committed WRAM DMA destinations, WMDATA wrap and excluded writes."""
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
  clc
  xce
  rep #$10
  ldx #$1fff
  txs
  sep #$20
  lda #$80
  sta $2100
  lda #$aa
  sta.l $7f2200
  lda #$cc
  sta.l $7e0003
  lda #$ff
  sta $2181
  sta $2182
  lda #$01
  sta $2183
  stz $4300
  lda #$80
  sta $4301
  lda #<Data
  sta $4302
  lda #>Data
  sta $4303
  stz $4304
  lda #$03
  sta $4305
  stz $4306
  lda #$01
  sta $420b
  lda #$44
  sta $2180
  ; Reverse DMA from a PPU register to the A-bus WRAM window.
  lda #$80
  sta $4300
  lda #$3e
  sta $4301
  stz $4302
  lda #$01
  sta $4303
  lda #$7e
  sta $4304
  lda #$02
  sta $4305
  lda #$01
  sta $420b
  ; A-bus writes to B-bus registers are blocked by the hardware.
  lda #$80
  sta $4302
  lda #$21
  sta $4303
  stz $4304
  lda #$01
  sta $4305
  sta $420b
  ; HDMA writes one byte per frame to WMDATA.
  lda #$34
  sta $2181
  lda #$12
  sta $2182
  stz $2183
  stz $4310
  lda #$80
  sta $4311
  lda #<Table
  sta $4312
  lda #>Table
  sta $4313
  stz $4314
WaitVBlank:
  lda $4212
  bpl WaitVBlank
  lda #$02
  sta $420c
Loop:
  bra Loop
Data:
  .db $11,$22,$33
Table:
  .db $01,$55,$00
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
        EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='wram-transfer-witness')
    mcp = McpProcess(ROOT / 'target/release/emucap-mcp', env, out / 'mcp.log')
    launch_id = None
    rows = []
    def call(method, params=None):
        if method == 'set_breakpoint': params = {**params, 'end': params.get('end',params['start'])}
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
            name='wram-transfer-witness', display=False, start_frozen=True))
        launch_id = launch['launch_id']
        status = call('status')
        kind = 'snes_wram_transfer_write'
        assert any(x['kind']==kind for x in status['breakpoint_kinds'])
        call('set_breakpoint',dict(kind=kind,memory_type='snesWorkRam',start=0,end=0x1ffff,pause_on_hit=False))
        call('step',dict(unit='frames',count=2))
        hits = [e for e in call('poll_events')['events'] if e.get('kind')==kind]
        assert len(hits)>=6, hits
        assert [(e['address'],e['value']) for e in hits[:3]]==[(0x1ffff,0x11),(0,0x22),(1,0x33)], hits
        assert all(e['channel']==0 and not e['hdma'] and not e['direction_to_bus_a'] for e in hits[:3])
        assert [e['address'] for e in hits[3:5]]==[0x100,0x101], hits
        assert all(e['direction_to_bus_a'] and e['channel']==0 and not e['hdma'] for e in hits[3:5])
        expected = bytes(e['value'] for e in hits[3:5]).hex()
        assert call('read_memory',dict(memory_type='snesWorkRam',address=0x100,length=2))['hex']==expected
        assert all(e['hdma'] and e['channel']==1 and e['value']==0x55 for e in hits[5:]), hits
        assert [e['address'] for e in hits[5:]]==list(range(0x1234,0x1234+len(hits)-5)), hits
        assert call('read_memory',dict(memory_type='snesWorkRam',address=2,length=2))['hex']=='44cc'
        assert not any(e['address'] in (2,3,0x12200) for e in hits), hits
        assert all(e['phase']=='after_write' and e['clock']['domain']=='snes_master' for e in hits)
        assert [e['clock']['value'] for e in hits]==sorted(e['clock']['value'] for e in hits)
        call('clear_all_breakpoints')
        call('step',dict(unit='frames',count=1))
        assert not [e for e in call('poll_events')['events'] if e.get('kind')==kind]
        call('stop', {'launch_id':launch_id})
        launch_id=None
        launched=call('launch',dict(content_path=str(out/'fixture.sfc'),system='snes',
            name='wram-transfer-stop',display=False,start_frozen=True))
        launch_id=launched['launch_id']
        call('set_breakpoint',dict(kind=kind,memory_type='snesWorkRam',start=0x1ffff,end=0x1ffff,
            value=0x11,pause_on_hit=True,snapshot=['snesWorkRam:0x1ffff:1']))
        stopped=call('step',dict(unit='frames',count=2))
        assert stopped['status']=='interrupted' and stopped['state']=='frozen', stopped
        stopped_hits=[e for e in call('poll_events')['events'] if e.get('kind')==kind]
        assert len(stopped_hits)==1 and stopped_hits[0]['address']==0x1ffff, stopped_hits
        assert stopped_hits[0]['snapshot']==[{'memory_type':'snesWorkRam','address':0x1ffff,'hex':'11'}], stopped_hits
        observed = ['wmdataport_wrap','reverse_dma','hdma','cpu_excluded','blocked_transfer_excluded','clear','snapshot']
        hashes = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in
            [default_binary(), ROOT / 'adapters/mesen2/emucap-core.lua', ROOT / 'adapters/mesen2/emucap-snes.lua', out / 'fixture.sfc']}
        (out / 'result.json').write_text(json.dumps({'passed': True, 'hashes': hashes,
            'observed': sorted(observed)}, indent=2))
        print('WRAM transfer destinations and exclusions passed')
    finally:
        try:
            if launch_id: call('stop', {'launch_id': launch_id})
        finally:
            mcp.close()


if __name__ == '__main__':
    main()
