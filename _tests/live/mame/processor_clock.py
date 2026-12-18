#!/usr/bin/env python3
"""Compare native instruction-hook samples across steps and save restoration."""
import argparse
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness


def free_port():
    """Check both Emucap and MAME's derived GDB port before launching."""
    for _ in range(128):
        with socket.socket() as control, socket.socket() as debugger:
            port = 20000 + secrets.randbelow(44536)
            try:
                control.bind(('127.0.0.1', port))
                debugger.bind(('127.0.0.1', port + 1000))
            except OSError:
                continue
            return port
    raise RuntimeError("No available MAME control and GDB port pair")


def verify(profile, binary, out):
    out.mkdir(parents=True, exist_ok=False)
    plan_args = dict(profile['launch_plan'])
    if plan_args['system'] == 'pc98':
        media = Path(plan_args['content_path'])
        assert media.suffix.lower() == '.hdi', media
        copy = out / media.name
        shutil.copyfile(media, copy)
        plan_args['content_path'] = str(copy)
    env = {**os.environ, **profile.get('env', {}), 'EMUCAP_REPO_ROOT': str(ROOT),
           'EMUCAP_PORT': str(free_port()), 'EMUCAP_EMU_HOME': str(out / 'home'),
           'MAME_BIN': str(binary), 'EMUCAP_NEOGEO_MAME_BIN': str(binary)}
    w = Witness(out, env)
    launch = None

    def step_sample():
        done = w.call('step', {'unit': 'instructions', 'count': 1})
        assert done['status'] == 'completed', done
        sample = w.call('get_state')['last_cpu_hook']
        assert sample and sample['runtime_generation'] == launch['launch_id'], sample
        assert sample['boundary'] == 'pre_instruction' and sample['hook_pc'] is not None, sample
        assert sample['clock']['domain'] == 'mame.device_execute', sample
        assert sample['clock']['valid'] and sample['clock']['unit'] == 'device_cycle', sample
        return sample

    try:
        w.process.initialize()
        w.call('bootstrap')
        plan = w.call('launch_plan', plan_args)
        if plan.get('next_action', {}).get('kind') == 'review_input':
            plan = w.call('launch_plan', plan['next_action']['then_call']['arguments'])
        assert plan['ready_to_launch'], plan
        launch = w.call('launch', {**plan['preferred_launcher']['args'], 'display': False, 'sound': False})
        status = w.call('status')
        assert status['processor_clock_capability']['observation'] == 'last_debugger_hook', status
        if status['state'] != 'frozen':
            w.call('pause')
        start = step_sample()
        assert w.call('get_state')['last_cpu_hook'] == start
        end = step_sample()
        assert start['cpu'] == end['cpu'] and start['clock_epoch'] == end['clock_epoch']
        assert start['hook_sequence'] < end['hook_sequence']
        assert start['clock']['value'] < end['clock']['value'], (start, end)
        state = {'path': str(out / 'clock.state')}
        if plan_args['system'] != 'pc98':
            w.call('step', {'unit': 'frames', 'count': 1})
        w.call('save_state', state)
        first = step_sample()
        second = step_sample()
        if plan_args['system'] != 'pc98':
            w.call('step', {'unit': 'frames', 'count': 1})
        w.call('load_state', state)
        replay = step_sample()
        assert first['clock_epoch'] != replay['clock_epoch'], (first, replay)
        replay_second = step_sample()
        assert [first['hook_pc'], second['hook_pc']] == [replay['hook_pc'], replay_second['hook_pc']]
        elapsed = second['clock']['value'] - first['clock']['value']
        assert elapsed == replay_second['clock']['value'] - replay['clock']['value'] and elapsed > 0
        if plan_args['system'] != 'pc98':
            assert first['clock'] == replay['clock']

        result = dict(system=plan_args['system'], start=start, end=end, first=first, replay=replay,
                      second=second, replay_second=replay_second, elapsed=elapsed)
        if plan_args['system'] == 'pc98':
            # A frame halt can precede the next CPU hook. Registers must still
            # be readable without advancing the machine or synthesizing a hook.
            done = w.call('step', {'unit': 'frames', 'count': 1})
            assert done['status'] == 'completed', done
            before = w.call('status')
            registers = w.call('get_state')
            assert isinstance(registers['state']['cpu.pc'], int), registers
            assert w.call('get_state') == registers
            after = w.call('status')
            assert before['state'] == after['state'] == 'frozen'
            assert before['frame'] == after['frame']
            result['frame_stop'] = {'frame': after['frame'], 'hook': registers.get('last_cpu_hook')}
    finally:
        try:
            if launch:
                w.call('stop', {'launch_id': launch['launch_id']})
        finally:
            w.process.close()
    (out / 'result.json').write_text(json.dumps(result, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--profile', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    verify(json.loads(args.profile.read_text()), args.binary.resolve(strict=True), args.output.resolve())
