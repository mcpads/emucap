#!/usr/bin/env python3
"""Verify the parked Allegrex clock through the managed headless MCP."""
import argparse
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port


def verify(content, output):
    output.mkdir(parents=True, exist_ok=False)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(output / 'home'),
               EMUCAP_REPO_ROOT=str(ROOT))
    witness = Witness(output, env)
    launch = None

    def sample():
        state = witness.call('get_state')
        obs = state['processor_observation']
        assert obs['cpu'] == 'allegrex' and obs['boundary'] == 'frozen'
        assert obs['clock']['frequency_hz'] > 0 and obs['clock']['unit'] == 'cpu_cycle'
        assert set(obs['vfpu_prefix']) == {'s', 't', 'd'}
        assert obs['runtime_generation'] == launch['launch_id']
        return state['state'], obs

    def step():
        assert witness.call('step', {'unit': 'instructions', 'count': 1})['status'] == 'completed'
        return sample()

    try:
        witness.process.initialize()
        witness.call('bootstrap')
        launch = witness.call('launch', dict(system='psp', content_path=str(content),
                                              display=False, sound=False))
        status = witness.call('status')
        assert status['processor_clock_capability']['boundaries'] == ['frozen']
        if status['state'] != 'frozen':
            witness.call('pause')
        entry, initial = sample()
        snapshot = str(output / 'entry.state')
        witness.call('save_state', dict(path=snapshot))
        assert sample() == (entry, initial)
        after, first = step()
        delta = first['clock']['value'] - initial['clock']['value']
        assert delta > 0 and first['clock_epoch'] == initial['clock_epoch']
        witness.call('load_state', dict(path=snapshot))
        restored, second = sample()
        assert restored == entry and second['clock'] == initial['clock']
        assert second['clock_epoch'] != initial['clock_epoch']
        replay, third = step()
        assert replay == after and third['clock'] == first['clock']
        assert third['clock_epoch'] == second['clock_epoch']
        assert witness.call('reset')['status'] == 'completed'
        _, reset = sample()
        assert reset['clock_epoch'] not in (initial['clock_epoch'], second['clock_epoch'])
        result = dict(entry=initial, stepped=first, restored=second, reset=reset, delta=delta)
    finally:
        try:
            if launch:
                assert witness.call('stop', dict(launch_id=launch['launch_id']))['stopped']
        finally:
            witness.process.close()
    (output / 'result.json').write_text(json.dumps(result, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--content', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    verify(args.content.resolve(), args.output.resolve())
