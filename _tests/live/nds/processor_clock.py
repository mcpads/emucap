#!/usr/bin/env python3
"""Park both processors and compare their clock and ARM registers over a restore."""
import argparse
import json
import os
from pathlib import Path
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port


def cartridge(path, programs=None, *, thumb_entries=(False, False),
              load_addresses=(0x02000000, 0x03800000), entry_addresses=None):
    image = bytearray(0x20000)
    image[:12] = b'EMUCAP CLOCK'
    image[12:16] = b'####'
    for index, (offset, address) in enumerate(zip((0x400, 0x800), load_addresses)):
        entry = (entry_addresses or load_addresses)[index]
        # ADD r0,r0,#1 ; B back to ADD. ARM mode on both cores.
        code = programs[index] if programs else struct.pack('<II', 0xE2800001, 0xEAFFFFFD)
        struct.pack_into('<4I', image, 0x20 + 16 * index, offset, entry | int(thumb_entries[index]), address, len(code))
        image[offset:offset + len(code)] = code
    struct.pack_into('<II', image, 0x80, len(image), 0x200)
    crc = 0xffff
    for value in image[:0x15e]:
        crc ^= value
        for _ in range(8):
            crc = (crc >> 1) ^ (0xa001 if crc & 1 else 0)
    struct.pack_into('<H', image, 0x15e, crc)
    path.write_bytes(image)


def verify(out):
    out.mkdir(parents=True, exist_ok=False)
    rom = out / 'clock.nds'
    cartridge(rom)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / 'home'),
               EMUCAP_REPO_ROOT=str(ROOT))
    witness = Witness(out, env)
    launch = None

    def sample():
        states = {}
        for cpu in ('arm9', 'arm7'):
            packet = witness.call('get_state', {'cpu': cpu})
            obs = packet['processor_observation']
            assert obs['cpu'] == cpu and obs['boundary'] == 'shared_parked'
            assert obs['runtime_generation'] == launch['launch_id']
            assert obs['decode_mode'] == ('thumb' if packet['state']['cpu.cpsr'] & 32 else 'arm')
            states[cpu] = packet
        a, b = [states[c]['processor_observation'] for c in states]
        assert a['clock_epoch'] == b['clock_epoch'] and a['scheduler_tick'] == b['scheduler_tick']
        return states

    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system='nds', content_path=str(rom), display=False, sound=False))
        status = witness.call('status')
        assert status['processor_clock_capability']['cpus'] == ['arm9', 'arm7']
        if status['state'] != 'frozen':
            witness.call('pause')
        start = sample()
        state_path = str(out / 'entry.state')
        witness.call('save_state', {'path': state_path})
        assert sample() == start
        assert witness.call('step', {'unit': 'frames', 'count': 1})['status'] == 'completed'
        end = sample()
        witness.call('load_state', {'path': state_path})
        restored = sample()
        for cpu in start:
            a, b, c = [x[cpu]['processor_observation'] for x in (start, end, restored)]
            assert a['clock_epoch'] == b['clock_epoch'] and c['clock_epoch'] != a['clock_epoch']
            assert b['clock']['value'] > a['clock']['value'] and a['clock'] == c['clock']
            assert restored[cpu]['state'] == start[cpu]['state']
        instructions = {}
        for cpu in start:
            witness.call('load_state', {'path': state_path})
            before = sample()[cpu]
            done = witness.call('step', {'cpu': cpu, 'unit': 'instructions', 'count': 1})
            assert done['status'] == 'completed' and done['cpu'] == cpu
            after = sample()[cpu]
            assert after['state']['cpu.pc'] == before['state']['cpu.pc'] + 4
            assert after['state']['cpu.r0'] == before['state']['cpu.r0'] + 1
            a, b = [packet['processor_observation'] for packet in (before, after)]
            assert a['clock_epoch'] == b['clock_epoch']
            instructions[cpu] = b['clock']['value'] - a['clock']['value']
            assert instructions[cpu] > 0
        result = dict(start=start, end=end, restored=restored, add_scheduler_ticks=instructions)
    finally:
        try:
            if launch:
                assert witness.call('stop', {'launch_id': launch['launch_id']})['stopped']
        finally:
            witness.process.close()
    (out / 'result.json').write_text(json.dumps(result, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', required=True, type=Path)
    verify(parser.parse_args().output.resolve())
