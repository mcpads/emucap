#!/usr/bin/env python3
"""Qualify decoder inputs and opcode prefetch stops on both interpreter cores."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import time

from processor_clock import ROOT, Witness, cartridge, free_port


def program(immediate):
    # ARM ADD r0,#imm; ADD r1,pc,#5; BX r1; skipped NOP.
    # Thumb MOVS r2,#imm; ADDS r2,#1; MOV r3,pc; SUBS r3,#24; BX r3 (back to ARM).
    return struct.pack('<4I5H', 0xe2800000 | immediate, 0xe28f1005, 0xe12fff11, 0xe1a00000,
                       0x2200 | immediate, 0x3201, 0x467b, 0x3b18, 0x4718)


def verify(out):
    out.mkdir(parents=True, exist_ok=False)
    rom = out/'mixed.nds'
    words = [program(3), program(7)]
    cartridge(rom, words)
    witness = Witness(out, dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out/'home'),
                                EMUCAP_REPO_ROOT=str(ROOT)))
    launch = None
    rows = []
    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system='nds', content_path=str(rom), sound=False, display=False))
        status = witness.call('status')
        assert status['instruction_stop_capability']['cpus'] == ['arm9','arm7']
        if status['state'] != 'frozen':
            witness.call('pause')
        origin = out/'origin.state'
        witness.call('save_state', dict(path=str(origin)))
        for index, (cpu, base) in enumerate([('arm9',0x02000000),('arm7',0x03800000)]):
            for offset,width in [(4,4),(16,2)]:
                witness.call('load_state', dict(path=str(origin)))
                start = witness.call('get_state', dict(cpu=cpu))['processor_observation']
                pc = base + offset
                expected = int.from_bytes(words[index][offset:offset+width], 'little')
                bp = witness.call('set_breakpoint', dict(kind='exec', memory_type=cpu, start=pc, end=pc, pause_on_hit=True))
                witness.call('resume')
                deadline = time.monotonic()+5
                while True:
                    events = [e for e in witness.call('poll_events')['events'] if e.get('breakpoint_id') == bp['id']]
                    if events: break
                    if time.monotonic() > deadline: raise TimeoutError((cpu, pc))
                    time.sleep(.01)
                hit, = events
                fetch = hit['instruction_observation']
                assert hit['pc'] == hit['regs']['cpu.pc'] == fetch['address'] == fetch['pc'] == pc
                assert fetch['clock']['boundary']=='trigger_dispatch_start' and fetch['boundary']=='opcode_prefetch'
                assert fetch['clock_epoch']==start['clock_epoch'] and fetch['runtime_generation']==launch['launch_id']
                assert (fetch['cpu'],fetch['width_bytes'],fetch['value']) == (cpu,width,expected)
                assert fetch['decode_mode'] == ('thumb' if width==2 else 'arm')
                witness.call('clear_breakpoint', dict(id=bp['id']))
                boundary = out/f'{cpu}-{width}.state'
                witness.call('save_state', dict(path=str(boundary)))
                comparisons = []
                for restore in [False, True]:
                    if restore: witness.call('load_state', dict(path=str(boundary)))
                    before = witness.call('get_state', dict(cpu=cpu))['processor_observation']
                    assert before['decode_mode'] == fetch['decode_mode']
                    if restore: assert before['clock_epoch'] != fetch['clock_epoch']
                    # Replace code in RAM after prefetch. Native dispatch must retain the old latch.
                    replacement = (0x2200 | 0x5e) if width == 2 else 0xe3a0105e
                    encoded = replacement.to_bytes(width, 'little').hex()
                    witness.call('write_memory', dict(memory_type=cpu, address=pc, hex=encoded))
                    assert witness.call('read_memory', dict(memory_type=cpu, address=pc,length=width))['hex'].lower() == encoded
                    step = witness.call('step', dict(cpu=cpu, unit='instructions',count=1))
                    obs = step['instruction_observation']
                    assert obs['boundary']=='interpreter_dispatch' and obs['clock']['boundary']=='dispatch_start'
                    assert (obs['cpu'],obs['pc'],obs['value'],obs['width_bytes'],obs['decode_mode']) == (cpu,pc,expected,width,fetch['decode_mode'])
                    assert obs['runtime_generation'] == launch['launch_id'] and obs['clock_epoch'] == before['clock_epoch']
                    assert obs['clock']['value'] == before['clock']['value']
                    assert step['state']['cpu.r2' if width==2 else 'cpu.r1'] == ((3,7)[index] if width==2 else base+17)
                    comparisons.append(obs)
                # Step across the mode exchange with a competing breakpoint on its destination.
                source = base + (8 if width == 4 else 24)
                destination = base + (16 if width == 4 else 0)
                if width == 2:
                    witness.call('step', dict(cpu=cpu, unit='instructions', count=3))
                bp = witness.call('set_breakpoint', dict(kind='exec', memory_type=cpu, start=destination,
                                                        end=destination, pause_on_hit=True))
                exchange = witness.call('step', dict(cpu=cpu, unit='instructions', count=1))
                dispatch = exchange['instruction_observation']
                assert (dispatch['pc'], dispatch['width_bytes'], dispatch['value']) == (
                    source, width, 0xe12fff11 if width == 4 else 0x4718)
                assert exchange['pc'] == destination
                assert bool(exchange['state']['cpu.cpsr'] & 32) == (width == 4)
                witness.call('clear_breakpoint', dict(id=bp['id']))
                rows.append(dict(cpu=cpu, file_offset=(0x400,0x800)[index]+offset, fetch=fetch, dispatch=comparisons, mode_exchange=dispatch))
        (out/'result.json').write_text(json.dumps(dict(rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
                                                       host_binary_sha256=hashlib.sha256(Path(launch['binary']).read_bytes()).hexdigest(),
                                                       observations=rows),indent=2)+'\n')
    finally:
        try:
            if launch: witness.call('stop', dict(launch_id=launch['launch_id']))
        finally: witness.process.close()


if __name__ == '__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    verify(parser.parse_args().output.resolve())
