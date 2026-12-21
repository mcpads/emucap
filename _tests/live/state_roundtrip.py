#!/usr/bin/env python3
"""Opt-in save/load round-trip witness on one live adapter.

Saves a state through Control, overwrites guest RAM, loads the state and requires the bytes
restored. When the adapter advertises `probe`, it also probes the saved state and runs one
regression savestate case built from it. Pass --external-state to exercise a trusted
save from a different run with the same content and emulator build.
"""
import argparse
import json
import os
import subprocess
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from observation_speed import ROOT, Witness, free_port, instruction_units, warmup  # noqa: E402


def seek_handheld_instruction(call, status, facts, phase='save'):
    """Catch the next real fetch after a handheld CPU sleeps through idle steps."""
    buses = [r for r in status.get('memory_regions', [])
             if r['memory_type'] in ('gameboyMemory', 'gbaMemory') and r['size'] > 0]
    assert len(buses) == 1, f'no safe instruction halt before {phase}'
    bus = buses[0]
    for _ in range(3):
        point = call('set_breakpoint', {
            'kind': 'exec', 'memory_type': bus['memory_type'],
            'start': 0, 'end': bus['size'] - 1, 'pause_on_hit': True})['id']
        try:
            hit = call('step', {'unit': 'frames', 'count': 2})
            assert hit['status'] == 'interrupted' and hit.get('breakpoint_id') == point, hit
            events = call('poll_events')['events']
            assert any(e.get('type') == 'breakpoint_hit' and e.get('kind') == 'exec'
                       and e.get('breakpoint_id') == point for e in events), 'missing fetch event'
        finally:
            call('clear_breakpoint', {'id': point})
        facts[f'fetch_breaks_before_{phase}'] = facts.get(f'fetch_breaks_before_{phase}', 0) + 1
        step = call('step', {'unit': 'instructions', 'count': 1})
        assert step['status'] == 'completed' and step['count'] == 1, step
        facts[f'instruction_steps_before_{phase}'] = facts.get(f'instruction_steps_before_{phase}', 0) + 1
        facts['halt_savestate_safe'] = call('status').get('halt_savestate_safe')
        if facts['halt_savestate_safe'] is True:
            return
    raise AssertionError('no safe instruction halt after three handheld fetches')


def prepare_regression(call, status, facts):
    """A completed probe can leave a sleeping CPU ineligible for the next load."""
    if any(r['memory_type'] in ('gameboyMemory', 'gbaMemory')
           for r in status.get('memory_regions', [])):
        current = call('status')
        assert current['runtime_instance']['launch_id'] == status['runtime_instance']['launch_id']
        if current.get('halt_savestate_safe') is False:
            seek_handheld_instruction(call, current, facts, 'regression')


def disturb(w, status):
    """Overwrite 16 guest bytes and return a reader for them with their prior value."""
    # ROM windows accept debugger writes but are not part of a save state.
    windows = sorted(status['memory_batch_capability']['windows'],
                     key=lambda window: 'ram' not in window['memory_type'].lower())
    for window in windows:
        if window['length'] < 16:
            continue
        probe = {'memory_type': window['memory_type'],
                 'address': window['address'] + min(0x100, window['length'] - 16), 'length': 16}
        original = w.call('read_memory', probe)['hex']
        changed = bytes(byte ^ 0xFF for byte in bytes.fromhex(original)).hex()
        _, failed = w.call_result('write_memory', {'memory_type': probe['memory_type'],
                                                   'address': probe['address'], 'hex': changed})
        if not failed and w.call('read_memory', probe)['hex'] == changed:
            return (lambda: w.call('read_memory', probe)['hex']), original
    raise AssertionError('no writable memory window; restore cannot be shown')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system')
    parser.add_argument('--pc98-backend', choices=('mame', 'np2kai'),
                        help='select the backend when resolving a PC-98 launch plan')
    parser.add_argument('--content', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--suffix', default='.state')
    parser.add_argument('--external-state', type=Path,
                        help='trusted native state from a previous run, outside this output directory')
    parser.add_argument('--warmup-frames', type=int, default=120)
    parser.add_argument('--launch', default='{}', help='extra launch arguments as JSON')
    parser.add_argument('--installed-home', action='store_true',
                        help='use the installed emulator home and its firmware instead of a fresh one')
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    content = args.content.resolve()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()))
    if not args.installed_home:
        env['EMUCAP_EMU_HOME'] = str(out / 'home')
    w = Witness(out, env)
    facts = {}
    launch_id = None
    try:
        w.process.initialize()
        w.call('bootstrap')
        request = {'content_path': str(content)}
        if args.system:
            request['system'] = args.system
        if args.pc98_backend:
            request['pc98_backend'] = args.pc98_backend
        plan = w.call('launch_plan', request)
        if not plan['ready_to_launch'] and plan.get('next_action', {}).get('kind') == 'review_input':
            plan = w.call('launch_plan', plan['next_action']['then_call']['arguments'])
        assert plan['ready_to_launch'], plan.get('next_action')
        launch_args = {**plan['preferred_launcher']['args'], 'display': False, 'sound': False,
                       **json.loads(args.launch)}
        launch_id = w.call('launch', launch_args)['launch_id']
        status = w.call('status')
        assert status['runtime_instance']['launch_id'] == launch_id, status
        facts['adapter'] = status['runtime_instance']['adapter']
        facts['server_build'] = status['server_build']
        if status['state'] != 'frozen':
            w.call('pause')
        warmup(w, status, args.warmup_frames)

        saved = out / f'saved{args.suffix}'
        save_args = {'path': str(saved)}
        features = status.get('emulator_identity', {}).get('host_features', [])
        if 'instruction_snapshot_capture' in features:
            save_args['snapshot_key'] = 'roundtrip-witness'
        reply, failed = w.call_result('save_state', save_args)
        for attempt in range(3):
            if not failed:
                break
            # A refused save must leave this path available for the same request.
            error = reply.get('error')
            code = error.get('code') if isinstance(error, dict) else reply.get('error_code')
            assert code == 'unsafe_halt' and instruction_units(status), reply
            facts['refused_save_left_file'] = saved.exists()
            assert not saved.exists(), 'unsafe_halt left the save destination occupied'
            if 'snapshot_key' in save_args:
                assert reply.get('receipt_issued') is False, reply
                save_args['snapshot_key'] = f'roundtrip-witness-{attempt}'
            # A halted handheld CPU can wait through many idle cycles for an
            # interrupt. Cover the same longer intervals as observation_speed.
            for count in (1, 1, 5, 23, 101, 499, 2003):
                step = w.call('step', {'unit': 'instructions', 'count': count})
                assert step['status'] == 'completed' and step['count'] == count, step
                facts['instruction_steps_before_save'] = facts.get('instruction_steps_before_save', 0) + count
                facts['halt_savestate_safe'] = w.call('status').get('halt_savestate_safe')
                if facts['halt_savestate_safe'] is not False:
                    break
            else:
                seek_handheld_instruction(w.call, status, facts)
            reply, failed = w.call_result('save_state', save_args)
        assert not failed, reply
        facts['save_arguments'] = sorted(save_args)
        facts['saved_bytes'] = saved.stat().st_size
        assert facts['saved_bytes'] > 0

        read, at_save = disturb(w, status)
        w.call('load_state', {'path': str(saved)})
        assert read() == at_save, 'load_state did not restore the overwritten guest bytes'
        facts['guest_restored'] = True

        if args.external_state:
            # Load before observing the reference bytes. This save can have a different frame.
            external = args.external_state.resolve(strict=True)
            assert not external.is_relative_to(out)
            w.call('load_state', {'path': str(external)})
            read, original = disturb(w, status)
            w.call('load_state', {'path': str(external)})
            assert read() == original, 'external save did not restore the overwritten guest bytes'
            facts['external_restored'] = True
            saved = external

        if 'probe' in status.get('methods', []):
            window = status['memory_batch_capability']['windows'][0]
            target = {'memory_type': window['memory_type'], 'address': window['address'], 'length': 1}
            describe = w.call('debug', {'operation': 'describe'})
            revision = describe['capability_revision']
            probed = w.call('debug', {
                'operation': 'probe', 'known_capability_revision': revision,
                'arguments': {**target, 'state': str(saved), 'frame': 2}})
            facts['probe'] = probed.get('status')
            assert facts['probe'] == 'completed', probed

            cli = ROOT / 'target/release/emucap'
            value = probed.get('hex') or probed.get('value') or ''
            suite = out / 'suite'
            identity = []
            if content.suffix.lower() in {'.cue', '.toc', '.ccd', '.m3u', '.gdi'}:
                info = w.call('get_rom_info')
                assert info.get('content_identity_binding') == 'prelaunch', info.keys()
                assert info['rom_sha1'] == 'sha256-' + info['content_identity']['digest']
                identity = ['--content-id', info['rom_sha1']]
                facts['composite_binding'] = info['content_identity']['scope']
            subprocess.run([str(cli), 'regression', 'add', str(suite), '--id', 'saved', '--desc',
                            'state round-trip witness', '--from-savestate', str(saved),
                            '--advance', '2', '--rom', str(content), *identity, '--expect', 'present',
                            '--predicate', f"{target['memory_type']}:{target['address']}:1:eq:0x{value[:2]}"],
                           check=True, capture_output=True, text=True)
            prepare_regression(w.call, status, facts)
            result = w.call('analysis', {'operation': 'regression_run',
                                         'arguments': {'suite_dir': str(suite)}})
            verdicts = [case.get('verdict') for case in result.get('cases', [])]
            assert verdicts == ['pass'], result
            facts['regression'] = verdicts
            if identity:
                # A stale graph pin must be refused even for an unchanged entry file.
                path = suite / 'saved' / 'case.json'
                original = path.read_bytes()
                case = json.loads(original)
                digest = case['rom']['sha1']
                assert digest == info['rom_sha1']
                case['rom']['sha1'] = digest[:-1] + ('0' if digest[-1] != '0' else '1')
                try:
                    path.write_text(json.dumps(case))
                    failed = w.call('analysis', {'operation': 'regression_run',
                                                'arguments': {'suite_dir': str(suite)}})
                    assert [c['verdict'] for c in failed['cases']] == ['rom_mismatch'], failed
                    facts['wrong_content_rejected'] = True
                finally:
                    path.write_bytes(original)
        facts['result'] = 'passed'
    finally:
        try:
            if launch_id:
                stopped = w.call('stop', {'launch_id': launch_id})
                assert stopped['launch_id'] == launch_id and stopped['stopped'], stopped
                assert stopped['processes']['completed'], stopped
                facts['stopped'] = True
        finally:
            w.process.close()
            (out / 'facts.json').write_text(json.dumps(facts, indent=2))
            print(json.dumps(facts, indent=2))


if __name__ == '__main__':
    main()
