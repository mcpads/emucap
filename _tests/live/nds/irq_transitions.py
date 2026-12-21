#!/usr/bin/env python3
"""Read both native IRQ transitions over managed MCP and test cursor ownership."""
import argparse
import json
import os
from pathlib import Path
import struct

from dispatch_recording import generated_rom
from processor_clock import ROOT, Witness, cartridge, free_port


def run(args, masked):
    out = args.output.resolve() / ('ime-disabled' if masked else 'both-enabled')
    out.mkdir(parents=True, exist_ok=False)
    rom = out / 'irq.nds'
    if masked:
        # CPU loads use architectural word-wide MMIO reads. The GDB byte-access
        # path does not implement IE reads on both cores.
        words = [0xe321f01f, 0xe3a04301, 0xe3a05008, 0xe1c450b4,
                 0xe3a05001, 0xe5845210, 0xe3a05000, 0xe5845208,
                 0xe5946210, 0xe5947214, 0xe5948208, 0xeafffffb]
        program = struct.pack('<12I', *words)
        cartridge(rom, [program,program])
    else:
        generated_rom(rom)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out/'home'), EMUCAP_REPO_ROOT=str(ROOT))
    if args.binary:
        env['EMUCAP_DESMUME_BIN'] = str(args.binary.resolve())
    witness = Witness(out, env, args.mcp)
    launch = None
    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system='nds', content_path=str(rom), display=False, sound=False))
        status = witness.call('status')
        revision = status['capability_revision']
        if status['state'] != 'frozen':
            witness.call('pause')
        def debug(params, error=False):
            return witness.call('debug', dict(operation='read_irq_transitions', known_capability_revision=revision, arguments=params), error=error)
        def step():
            assert witness.call('step', dict(unit='frames', count=2))['status'] == 'completed'
        start = debug({})['next_cursor']
        save = str(out/'entry.state')
        witness.call('save_state', dict(path=save))
        step()
        def read(cursor):
            page = debug(dict(cursor=cursor, limit=1))
            rest = debug(dict(cursor=page['next_cursor']))
            assert rest['next_cursor']['next_sequence'] == page['end_sequence']
            assert debug(dict(cursor=rest['next_cursor']))['entries'] == []
            return page['entries'] + rest['entries']
        entries = read(start)
        if masked:
            assert entries == []
            for cpu in ('arm9','arm7'):
                regs = witness.call('get_state',dict(cpu=cpu))['state']
                assert regs['cpu.r8'] == 0
                assert regs['cpu.r6'] & regs['cpu.r7'] & 1
        else:
            for cpu, vector in (('arm9',0xffff0018),('arm7',0x18)):
                accepted, returned = [e for e in entries if e['cpu'] == cpu][:2]
                assert accepted['kind'] == 'irq_accepted' and accepted['destination_pc'] == vector
                assert returned['kind'] == 'irq_return' and returned['destination_pc'] == accepted['pc']
                assert returned['opcode'] == 0xe25ef004
        witness.call('load_state',dict(path=save))
        # Saved clock is restored while the native epoch changes.
        restored = debug({})['next_cursor']
        assert restored['clock_epoch'] != start['clock_epoch']
        assert 'IRQ cursor' in str(debug(dict(cursor=start), error=True))
        step()
        replay = read(restored)
        # Decoder ordinals run for the lifetime of the process. Compare guest state and clocks.
        def coordinates(rows):
            return [{k:v for k,v in r.items() if 'ordinal' not in k and k != 'sequence'} for r in rows]
        assert coordinates(entries) == coordinates(replay)
        foreign = dict(restored, generation='different-launch')
        assert 'IRQ cursor' in str(debug(dict(cursor=foreign), error=True))
        retained = None
        if not masked:
            # Four transitions per VBlank in this image. Force eviction and
            # reject the old cursor even though its epoch and launch still match.
            assert witness.call('step',dict(unit='frames',count=260))['status'] == 'completed'
            page = debug(dict(limit=1))
            retained = [page['first_retained'],page['end_sequence']]
            assert 0 < retained[0] == retained[1] - 1024
            assert page['entries'][0]['sequence'] == retained[0]
            assert 'IRQ cursor' in str(debug(dict(cursor=restored), error=True))
        (out/'result.json').write_text(json.dumps(dict(build=status['server_build'],entries=entries,
            launch=launch['launch_id'],epochs=[start['clock_epoch'],restored['clock_epoch']],replayed=True,retained=retained),indent=2)+'\n')
    finally:
        try:
            if launch:
                assert witness.call('stop',dict(launch_id=launch['launch_id']))['stopped']
        finally:
            witness.process.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--binary',type=Path)
    parser.add_argument('--mcp',type=Path)
    args = parser.parse_args()
    for masked in (False, True):
        run(args,masked)
