#!/usr/bin/env python3
"""Check frozen R4300 decode context through the managed Core and its pinned test ROM."""
import argparse
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port


def verify(out):
    out.mkdir(parents=True, exist_ok=False)
    rom, = (ROOT / 'adapters/mupen64plus/work').glob('*/test/m64p_test_rom.v64')
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(out / 'home'),
               EMUCAP_PORT=str(free_port()))
    witness = Witness(out, env)
    launch = None

    def context():
        data = witness.call('get_state')
        pc = data['state']['pc']
        c = data['execution_context']
        assert c['virtual_pc'] == pc and c['fr'] == bool(c['cp0']['status'] & 0x04000000)
        if pc >> 29 in (4, 5):
            assert c['address_translation']['physical_address'] == pc & 0x1fffffff
        else:
            assert c['address_translation']['physical_address'] is None
        return data

    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system='n64', content_path=str(rom), display=False, sound=False))
        if witness.call('status')['state'] != 'frozen':
            witness.call('pause')
        snapshot = str(out / "original.state")
        witness.call("save_state", {"path":snapshot})
        before = context()
        assert before == context()
        entry = before['execution_context']
        physical = entry['address_translation']['physical_address']
        assert physical is not None and physical + 24 <= 8 * 1024 * 1024, entry
        pc = entry['virtual_pc']
        # Execute original test instructions in this private ROM's RDRAM. The branch
        # skips one word and executes ORI t0,zero,0x1234 in its delay slot.
        words = (0x00000000, 0x10000002, 0x34081234, 0, 0x40884800, 0)
        program = b''.join(w.to_bytes(4, 'big') for w in words)
        witness.call('write_memory', dict(memory_type='rdram', address=physical, hex=program.hex()))
        samples = []
        for count in range(4):
            assert witness.call('step', {'unit':'instructions','count':1})['status'] == 'completed'
            sample = context()
            last = sample['last_dispatch']
            assert last['runtime_generation'] == launch['launch_id']
            assert last['physical_address'] == (last['pc'] & 0x1fffffff)
            assert last['bytes'] == last['opcode'].to_bytes(4, 'big').hex()
            samples.append(sample)
        # The top-level debugger stops before the next instruction. The previous
        # run may have executed a nested delay slot as well as the branch.
        a,b,c,d = [s['last_dispatch'] for s in samples]
        assert [(x['pc']-pc,x['opcode']) for x in (a,b,c,d)] == [
            (0,words[0]),(8,words[2]),(16,words[4]),(20,words[5])]
        assert [x['delay_slot'] for x in (a,b,c,d)] == [False,True,False,False]
        assert samples[1]['state']['r8'] == 0x1234
        assert [b['ordinal']-a['ordinal'],c['ordinal']-b['ordinal'],d['ordinal']-c['ordinal']] == [2,1,1]
        assert len({x['clock_epoch'] for x in (a,b,c,d)}) == 1
        ticks = [x['clock']['value'] for x in (a,b,c,d)]
        assert all(y > x for x,y in zip(ticks,ticks[1:])), ticks
        assert samples[2]['execution_context']['cp0']['count'] == 0x1234
        # Install one guest TLB entry and fetch a word through it. Mapping is
        # observed at actual dispatch, including the direct-segment JR delay slot.
        after = samples[-1]
        start = after['execution_context']['address_translation']['physical_address']
        dest = 0x44000 if start >> 12 != 0x44 else 0x46000
        virtual = 0x00400000
        mtc0 = lambda rt, rd: 0x40800000 | (rt << 16) | (rd << 11)
        map_program = (
            mtc0(0,0), mtc0(0,5), 0x3C080040, mtc0(8,10),  # Index=0, PageMask=0, EntryHi=VA
            0x34080000 | ((dest >> 12) << 6) | 7, mtc0(8,2),  # EntryLo0 = PFN | D,V,G
            0x34080001, mtc0(8,3), 0x42000002,                # EntryLo1.G, TLBWI
            0x3C080040, 0x01000008, 0,                         # LUI t0; JR t0; NOP
        )
        witness.call('write_memory', dict(memory_type='rdram', address=dest, hex='34095678'))
        witness.call('write_memory', dict(memory_type='rdram', address=start,
                    hex=b''.join(w.to_bytes(4,'big') for w in map_program).hex()))
        for _ in range(len(map_program)+1):
            if context()['state']['pc'] == virtual:
                break
            witness.call('step', {'unit':'instructions','count':1})
        assert context()['state']['pc'] == virtual
        witness.call('step', {'unit':'instructions','count':1})
        mapped = context()
        observed = mapped['last_dispatch']
        assert observed['pc'] == virtual and observed['physical_address'] == dest
        assert observed['bytes'] == '34095678' and mapped['state']['r9'] == 0x5678
        epochs = [observed['clock_epoch']]
        witness.call('load_state', {'path':snapshot})
        result = context()['last_dispatch']
        assert result is None or result['clock_epoch'] != epochs[0]
        witness.call('step', {'unit':'instructions','count':1})
        epochs.append(context()['last_dispatch']['clock_epoch'])
        assert epochs[0] != epochs[1]
        scheduled = witness.call('reset')
        assert scheduled['status'] == 'scheduled' and scheduled['pc_phase'] == 'request_boundary'
        assert context()['last_dispatch']['clock_epoch'] == epochs[1]
        for _ in range(6):
            witness.call('step', {'unit':'frames','count':20})
            result = context()['last_dispatch']
            if result and result['clock_epoch'] not in epochs:
                epochs.append(result['clock_epoch'])
                break
        assert len(epochs) == 3, epochs
    finally:
        try:
            if launch:
                assert witness.call('stop', {'launch_id':launch['launch_id']})['stopped']
        finally:
            witness.process.close()
    (out / 'result.json').write_text(json.dumps(dict(before=before,after=after,samples=samples,mapped=mapped,epochs=epochs),indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    verify(parser.parse_args().output.resolve())
