#!/usr/bin/env python3
"""Qualify complete Mega Drive interrupt service records against the guest, history and independent launches."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live/mesen2'))
from support import McpProcess

GUEST = importlib.import_module('md-interrupt-service')
ACCEPTED, RTE, FENCE, CPU = 'md_interrupt_accepted', 'md_rte_return', 'md_interrupt_service_fence', 'md_cpu_instruction'
CLASSES = ['frame_boundary', CPU, 'md_instruction_fence', ACCEPTED, RTE, FENCE, 'frame_completed']
STACK = 0xff8000


def public(cli, *args, failure=False):
    done = subprocess.run([cli, *args], text=True, capture_output=True)
    if failure:
        assert done.returncode != 0, args
        return done.stderr.strip()
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inspect(bundle):
    """Return accepted rows, RTE rows and fences after pairing each service with the CPU stream."""
    accepted, returns, fences = [], [], []
    resume = last = None
    with (bundle / 'events/segment-000.ndjson').open() as stream:
        for line in stream:
            event = json.loads(line)
            row = event['payload']
            if event['class'] == CPU:
                if resume:
                    assert (row['pc'], row['sr']) == resume[:2] and row['a7'] == resume[2], (row, resume)
                    resume = None
                last = row
            elif event['class'] == ACCEPTED:
                assert resume is None and event['clock']['tick'] == row['end_tick'] == row['start_tick'] + 44
                assert row['vector'] == 24 + row['level'] and row['handler_pc'] == GUEST.HANDLERS[row['level']]
                assert (last is None or row['next_cpu_ordinal'] == last['ordinal'] + 1) and row['frame'] == STACK - 6
                resume = (row['handler_pc'], row['handler_sr'], row['frame'])
                accepted.append(row)
            elif event['class'] == RTE:
                assert resume is None and last['opcode'] == 0x4e73 and row['cpu_ordinal'] == last['ordinal']
                assert row['sr'] == last['sr'] and row['frame'] == last['a7']
                resume = (row['return_pc'], row['restored_sr'], row['frame'] + 6)
                returns.append(row)
            elif event['class'] == FENCE:
                fences.append(row)
    assert resume is None and len(fences) == 2 and not fences[0]['closing'] and fences[1]['closing']
    assert [row['index'] for row in accepted] == list(range(fences[0]['accepted'], fences[1]['accepted']))
    assert [row['index'] for row in returns] == list(range(fences[0]['returns'], fences[1]['returns']))
    return accepted, returns, fences


def reseal(cli, original, root):
    def wrong_owner(event):
        event['payload']['next_cpu_ordinal'] += 1
    def wrong_status(event):
        event['payload']['restored_sr'] ^= 0x0100
    cases = [('wrong-owner', ACCEPTED, wrong_owner, 'MD accepted interrupt outside its next CPU dispatch'),
             ('omitted-service', ACCEPTED, None, 'MD accepted interrupt index differs from independent count'),
             ('omitted-return', RTE, None, 'MD RTE index differs from independent count'),
             ('wrong-status', RTE, wrong_status, 'MD dispatch differs from the state its interrupt service left')]
    reasons = {}
    for name, target, change, expected in cases:
        with tempfile.TemporaryDirectory(dir=root) as temporary:
            copy = Path(temporary) / original.name
            shutil.copytree(original, copy)
            manifest = json.loads((original / 'manifest.json').read_bytes())
            (member,) = [entry for entry in manifest['members'] if entry['role'] == 'events']
            path, hit, count = copy / member['path'], False, 0
            with (original / member['path']).open('rb') as source, path.open('wb') as out:
                for line in source:
                    event = json.loads(line)
                    if not hit and event['class'] == target:
                        hit = True
                        if change is None:
                            continue
                        change(event)
                    event['sequence'] = count
                    out.write(json.dumps(event, separators=(',', ':')).encode() + b'\n')
                    count += 1
            assert hit
            manifest['counters']['events'] = member['records'] = count
            manifest['counters']['bytes'] = member['bytes'] = path.stat().st_size
            member['sha256'] = digest(path)
            (copy / 'manifest.json').write_text(json.dumps(manifest, separators=(',', ':')))
            reason = public(cli, 'verify-instruction-trace', copy, '--manifest-sha256',
                            digest(copy / 'manifest.json'), failure=True)
            assert expected in reason, (name, reason)
            reasons[name] = reason
    return reasons


def session(args, folder, rom, split):
    folder.mkdir()
    cli = args.bin / 'emucap'
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        port = listener.getsockname()[1]
    conditions = digest(ROOT / 'adapters/mednafen/md-repeatable-profile.json')
    env = dict(os.environ, EMUCAP_EMU_HOME=str(folder / 'home'), EMUCAP_START_FROZEN='1', EMUCAP_HEADLESS='1',
               MEDNAFEN_SOUND='0', EMUCAP_POST_CONNECT_GRACE='0', MEDNAFEN_BIN=str(args.binary),
               EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='md-interrupt-archive',
               EMUCAP_EXECUTION_PROFILE='repeatable', EMUCAP_REPEATABLE_PROFILE_ID='mednafen_md_repeatable',
               EMUCAP_REPEATABLE_CONDITIONS_SHA256=conditions)
    mcp = McpProcess(args.bin / 'emucap-mcp', env, folder / 'mcp.log')
    launch_id = None
    try:
        mcp.initialize(); mcp.tool('bootstrap', {})
        launch_id = mcp.tool('launch', dict(system='md', content_path=str(rom), name='md-interrupt-archive',
                             display=False, sound=False, start_frozen=True, execution_profile='repeatable'))['launch_id']

        def capture(origin, frames, budget=None):
            status = mcp.tool('status', {})
            assert set(CLASSES) <= {c['id'] for c in status['recording_capability']['event_classes']}
            movie = folder / f'neutral-{frames}.movie'
            movie.write_text(''.join(f'{frame}:\n' for frame in range(frames)))
            request = dict(frames=frames, origin=origin, event_classes=CLASSES, output_root=str(folder),
                           input_path=str(movie))
            if budget:
                request['limits'] = dict(max_events=budget)
            result = mcp.tool('debug', dict(operation='record_window', arguments=request,
                              known_capability_revision=status['capability_revision']))
            bundle = Path(result['bundle_path'])
            if budget:
                assert result['integrity'] != 'complete', result
                return public(cli, 'verify-instruction-trace', bundle, '--manifest-sha256',
                              result['manifest_sha256'], failure=True)
            proof = public(cli, 'verify-instruction-trace', bundle, '--manifest-sha256', result['manifest_sha256'])
            accepted, returns, fences = inspect(bundle)
            assert proof['md_interrupt_service'] == dict(
                first_accepted=fences[0]['accepted'], end_accepted=fences[1]['accepted'],
                first_return=fences[0]['returns'], end_return=fences[1]['returns'],
                levels=[sum(row['level'] == level for row in accepted) for level in range(1, 8)])
            history = mcp.tool('get_state', {})['md_interrupt_service']
            assert (history['accepted'], history['returns']) == (fences[1]['accepted'], fences[1]['returns'])
            for kind, rows in (('interrupts', accepted), ('rte', returns)):
                recorded = {row['index']: row for row in rows}
                for row in history[kind]:
                    if row['index'] in recorded:
                        assert all(recorded[row['index']][key] == value for key, value in row.items()), row
            reference = dict(bundle_path=str(bundle), manifest_sha256=result['manifest_sha256'])
            return reference, accepted, returns, proof

        first_ref, accepted, returns, first = capture('reset_release', 1 if split else 2)
        references, last, extras = [first_ref], first, {}
        counts = [[len(accepted), len(returns)]]
        if split:
            assert len(accepted) > 0 and returns[0]['frame'] == STACK - 6
            second_ref, more, more_returns, last = capture('next_frame_boundary', 1)
            references.append(second_ref)
            counts.append([len(more), len(more_returns)])
            assert more[0]['index'] == accepted[-1]['index'] + 1 and more[0]['epoch'] == accepted[0]['epoch']
            extras['loss'] = capture('next_frame_boundary', 1, 8)
            extras['resealed'] = reseal(cli, Path(first_ref['bundle_path']), folder)
            accepted, returns = accepted + more, returns + more_returns
        scope = dict(origin='reset_release', f_start=first['f_start'], f_end=last['f_end'])
        index = folder / 'campaign.ndjson'
        index.write_text(''.join(json.dumps(row) + '\n' for row in [scope, *references]))
        campaign = public(cli, 'verify-instruction-campaign', index)
        (folder / 'result.json').write_text(json.dumps(dict(counts=counts, archive=campaign, **extras), indent=2))
        return accepted, returns, index, campaign
    finally:
        try:
            if launch_id:
                mcp.tool('stop', dict(launch_id=launch_id))
        finally:
            mcp.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin', type=Path, default=ROOT / 'target/release')
    parser.add_argument('--binary', type=Path, default=ROOT / 'adapters/mednafen/work/mednafen/src/mednafen')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.bin, args.binary = args.bin.resolve(strict=True), args.binary.resolve(strict=True)
    out = args.output.resolve()
    out.mkdir(parents=True)
    rom = out / 'interrupt.bin'
    GUEST.fixture(rom)
    split = session(args, out / 'split', rom, True)
    whole = session(args, out / 'whole', rom, False)
    assert split[:2] == whole[:2]
    comparison = public(args.bin / 'emucap', 'compare-instruction-campaigns', split[2], whole[2])
    (out / 'comparison.json').write_text(json.dumps(comparison, indent=2))
    service = whole[3]['md_interrupt_service']
    print(json.dumps(dict(passed=True, accepted=len(whole[0]), returns=len(whole[1]), service=service,
                          instructions=whole[3].get('instruction_records'))))


if __name__ == '__main__':
    main()
