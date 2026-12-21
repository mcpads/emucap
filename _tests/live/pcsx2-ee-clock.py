#!/usr/bin/env python3
"""Check exact EE stops on two consecutive ADDIUs in a synthetic PS2 ELF."""
import argparse
import hashlib
import json
import os
import struct
import time
from pathlib import Path

from observation_speed import ROOT, Witness, free_port


ENTRY = 0x100000


def make_elf(path):
    # addiu t0,t0,1; addiu t1,t0,1; j ENTRY; nop
    code = struct.pack('<4I', 0x25080001, 0x25090001, 0x08040000, 0)
    ident = b'\x7fELF\x01\x01\x01' + bytes(9)
    header = struct.pack('<16sHHIIIIIHHHHHH', ident, 2, 8, 1, ENTRY, 52, 0,
                         0x20924001, 52, 32, 1, 0, 0, 0)
    segment = struct.pack('<8I', 1, 0x1000, ENTRY, ENTRY, len(code), len(code), 5, 0x1000)
    path.write_bytes((header + segment).ljust(0x1000, b'\0') + code)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bios', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--default-engine', action='store_true',
                        help='Check the x86 EE recompiler without requesting the interpreter')
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    content = out / 'clock.elf'
    make_elf(content)
    port = free_port()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(port),
               EMUCAP_EMU_HOME=str(out / 'home'), EMUCAP_PCSX2_BIOS=str(args.bios.resolve(strict=True)))
    env.pop('EMUCAP_PCSX2_EE_ENGINE', None)
    if not args.default_engine:
        env['EMUCAP_PCSX2_EE_ENGINE'] = 'interpreter'
    w = Witness(out, env)
    launch = None

    def arm(pc):
        return w.call('set_breakpoint', {'kind': 'exec', 'memory_type': 'ee',
                                         'start': pc, 'end': pc, 'pause_on_hit': True})['id']

    def wait_for_stop(address):
        w.call('resume')
        deadline = time.monotonic() + 120
        while w.call('status')['state'] != 'frozen':
            assert time.monotonic() < deadline, hex(address)
            time.sleep(0.05)
        return w.call('poll_events')

    def hit(breakpoint, address):
        batch = wait_for_stop(address)
        assert batch['dropped'] == 0 and len(batch['events']) == 1, batch
        event = batch['events'][0]
        state = w.call('get_state', {'groups': ['cpu']})
        assert event['pc'] == state['state']['cpu.pc'] == address
        assert event['breakpoint_id'] == breakpoint and event['regs'] == state['state']
        if args.default_engine:
            assert 'processor_observation' not in event and 'processor_observation' not in state
        else:
            sample = state['processor_observation']
            assert event['processor_observation'] == sample, (event, state)
            assert sample['pc'] == address and sample['runtime_generation'] == launch['launch_id']
            assert sample['clock']['valid'] and sample['clock']['domain'] == 'pcsx2.ee_interpreter_cycle_q3'
        w.call('clear_breakpoint', {'id': breakpoint})
        return state

    try:
        w.process.initialize()
        plan = w.call('launch_plan', {'content_path': str(content), 'system': 'ps2'})
        assert plan['ready_to_launch'], plan
        launch = w.call('launch', {**plan['preferred_launcher']['args'], 'display': False})
        assert launch.get('launched') and launch.get('connected'), launch
        w.call('pause')
        w.call('poll_events')
        a = hit(arm(ENTRY), ENTRY)
        capability = w.call('status').get('processor_clock_capability')
        if args.default_engine:
            assert capability is None, capability
        else:
            assert capability and capability['engine'] == 'ee_interpreter', capability
        state_path = out / 'origin.p2s'
        w.call('save_state', {'path': str(state_path)})
        assert w.call('get_state', {'groups': ['cpu']}) == a
        b = hit(arm(ENTRY + 4), ENTRY + 4)
        assert b['state']['cpu.t0'] == ((a['state']['cpu.t0'] + 1) & ((1 << 64) - 1))
        w.call('load_state', {'path': str(state_path)})
        restored = w.call('get_state', {'groups': ['cpu']})
        assert restored['state'] == a['state'] and 'processor_observation' not in restored
        c = hit(arm(ENTRY + 4), ENTRY + 4)
        if not args.default_engine:
            first, second, replayed = (x['processor_observation'] for x in (a, b, c))
            assert first['clock_epoch'] == second['clock_epoch'] < replayed['clock_epoch']
            # PCSX2 assigns ADDIU nine Q3 units, doubled when CP0 Config bit 18 is zero.
            delta = second['clock']['value'] - first['clock']['value']
            assert delta in (9, 18), delta
            delay_slot = arm(ENTRY + 12)
            proxy = wait_for_stop(ENTRY + 12)
            assert len(proxy['events']) == 1 and proxy['dropped'] == 0, proxy
            proxy_hit = proxy['events'][0]
            assert proxy_hit['pc'] == ENTRY + 8 and 'breakpoint_id' not in proxy_hit, proxy_hit
            parked = w.call('get_state', {'groups': ['cpu']})
            assert parked['state']['cpu.pc'] == ENTRY + 8
            assert 'processor_observation' not in proxy_hit and 'processor_observation' not in parked
            w.call('clear_breakpoint', {'id': delay_slot})
        (out / 'receipt.json').write_text(json.dumps({
            'system':'ps2','default_engine':args.default_engine, 'host_build':launch.get('host_build'),
            'content_sha256':hashlib.sha256(content.read_bytes()).hexdigest(),
            'a':a, 'b':b, 'after_restore':c,
        }, indent=2))
    finally:
        if launch and launch.get('launch_id'):
            w.call('stop', {'launch_id': launch['launch_id']})
        w.process.close()


if __name__ == '__main__':
    main()
