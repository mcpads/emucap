#!/usr/bin/env python3
"""Observe exact Z80 EmuTime on exec hits, instruction steps, reset and restore."""
import argparse
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port


def verify(system, firmware, output):
    output.mkdir(parents=True, exist_ok=False)
    rom = bytearray(0x4000)
    rom[:4] = b'AB\x10\x40'
    rom[0x10:0x14] = bytes.fromhex('00 3c 18 fc')  # NOP; INC A; JR 4010h
    cartridge = output / 'clock.rom'
    cartridge.write_bytes(rom)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(output / 'home'),
               EMUCAP_REPO_ROOT=str(ROOT))
    if firmware:
        env['EMUCAP_OPENMSX_FIRMWARE'] = str(firmware)
    witness = Witness(output, env)
    launch = None
    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system=system, content_path=str(cartridge),
                                              display=False, sound=False))
        status = witness.call('status')
        cap = status['processor_clock_capability']
        assert cap['ticks_per_second'] == 3_579_545 * 960, cap
        power_on = witness.call('get_state')
        clock = power_on['processor_observation']['clock']
        assert status['state'] == 'frozen' and status['recording']['frame'] == 0, status
        assert power_on['state']['PC'] == 0 and clock['valid'] and clock['value'] == 0, power_on
        bp = witness.call('set_breakpoint', dict(kind='exec', start=0x4010, end=0x4010,
                                                memory_type='memory', pause_on_hit=True))
        for _ in range(8):
            step = witness.call('step', dict(unit='frames', count=500))
            if step['status'] == 'interrupted' and step.get('reason') == 'breakpoint':
                break
        events = witness.call('poll_events')
        hit, = events['events']
        assert hit['pc'] == 0x4010 and events['dropped'] == 0, events
        before = witness.call('get_state')
        a = before['processor_observation']
        observed = hit['processor_observation']
        assert observed['boundary'] == 'pre_instruction' and hit['regs'] == before['state']
        assert a['clock'] == observed['clock'] and a['clock_epoch'] == observed['clock_epoch']
        witness.call('clear_breakpoint', dict(id=bp['id']))
        snapshot = str(output / 'entry.state')
        witness.call('save_state', dict(path=snapshot))
        deltas = []
        for attempt in range(2):
            start = witness.call('get_state')['processor_observation']
            assert start['clock'] == a['clock']
            assert (start['clock_epoch'] == a['clock_epoch']) == (attempt == 0)
            assert witness.call('step', dict(unit='instructions', count=1))['status'] == 'completed'
            after = witness.call('get_state')
            assert after['state']['PC'] == 0x4011, after
            b = after['processor_observation']
            assert start['clock_epoch'] == b['clock_epoch']
            delta = b['clock']['value'] - start['clock']['value']
            assert delta > 0
            deltas.append(delta)
            if attempt == 0:
                witness.call('load_state', dict(path=snapshot))
        assert deltas[0] == deltas[1], deltas
        witness.call('reset')
        reset = witness.call('get_state')['processor_observation']
        assert reset['clock_epoch'] not in (a['clock_epoch'], b['clock_epoch'])
        result = dict(system=system, ticks_per_second=cap['ticks_per_second'], nop_ticks=deltas,
                      server_build=status['server_build'], power_on_clock=clock, initial=a, after_reset=reset)
    finally:
        try:
            if launch:
                assert witness.call('stop', dict(launch_id=launch['launch_id']))['stopped']
        finally:
            witness.process.close()
    (output / 'result.json').write_text(json.dumps(result, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system', choices=['msx', 'msx1', 'msx2', 'msx2p'], required=True)
    parser.add_argument('--firmware', type=Path)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    verify(args.system, args.firmware, args.output.resolve())
