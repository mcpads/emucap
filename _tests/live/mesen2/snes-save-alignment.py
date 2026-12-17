#!/usr/bin/env python3
"""Record from a hash-bound external SNES state and challenge the declared entry."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import socket
import shutil
import tempfile
import subprocess

from support import McpProcess, ROOT, default_binary

cartridge = runpy.run_path(str(Path(__file__).with_name('snes-instruction-trace.py')))['cartridge']


def first_instruction(bundle, event_class):
    with (bundle/'events/segment-000.ndjson').open() as stream:
        event = next(e for line in stream if (e := json.loads(line))['class'] == event_class)
    payload = event['payload']
    boundary = {field: payload[field] for field in ('pc', 'cpu_cycle', 'a', 'x', 'y', 'd', 'sp', 'emulation')}
    return dict(boundary, master_clock=event['clock']['tick'], db=payload['dbr'], p=payload['ps'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, default=default_binary())
    parser.add_argument('--cli', type=Path, default=ROOT/'target/release/emucap')
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--campaign', action='store_true', help='verify continuation from the external save across a second window')
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    bundles = root/'bundles'
    bundles.mkdir()
    rom, state, movie = root/'loop.sfc', root/'origin.mss', root/'neutral.movie'
    cartridge(rom, False)
    movie.write_text('0:\n')
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        port = listener.getsockname()[1]
    env = dict(os.environ, EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_PORT=str(port),
               EMUCAP_REPO_ROOT=str(ROOT), MESEN_BIN=str(args.binary.resolve(strict=True)))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)

    def call(name, params):
        result = mcp.tool(name, params, timeout=180)
        with (root/'requests.jsonl').open('a') as stream:
            stream.write(json.dumps(dict(tool=name, params=params, result=result))+'\n')
        return result

    def launch():
        return call('launch', dict(content_path=str(rom), system='snes', name='snes-alignment',
                    execution_profile='repeatable', start_frozen=True, display=False, sound=False))['launch_id']

    def capture(**params):
        status = call('status', {})
        return call('debug', dict(operation='record_window', known_capability_revision=status['capability_revision'],
                    arguments=dict(output_root=str(bundles), frames=1, input_path=str(movie), **params)))

    try:
        mcp.initialize()
        call('bootstrap', {})
        first = launch()
        try:
            call('step', dict(unit='instructions', count=17))
            saved = call('save_state', dict(path=str(state), snapshot_key='external-origin'))
            assert saved['receipt_issued']
            call('load_state', dict(path=str(state)))
            call('step', dict(unit='frames', count=1))
            # An independent passive breakpoint samples the first CPU dispatch after the step.
            # The fixture consists only of NOP, CLC, BRA, so the reset emulation mode persists.
            call('set_breakpoint', dict(kind='exec', memory_type='snesMemory', start=0, end=0xffffff, pause_on_hit=False))
            call('step', dict(unit='instructions', count=3))
            hit = next(e for e in call('poll_events', {})['events'] if e.get('kind') == 'exec')
            r, clock = hit['regs'], hit['processor_observation']
            anchor = {k:r[k] for k in ('pc','a','x','y','d','sp')}
            anchor.update(master_clock=clock['master_clock'], cpu_cycle=clock['clock']['value'],
                          db=r['dbr'], p=r['ps'], emulation=True)
        finally:
            call('stop', {'launch_id': first})
        save = dict(path=str(state), bytes=state.stat().st_size, sha256=hashlib.sha256(state.read_bytes()).hexdigest(),
                    alignment_frames=1, alignment=anchor)
        fence = 'snes_instruction_counter_fence' if args.campaign else 'snes_instruction_fence'
        classes = ['frame_boundary', fence, 'snes_cpu_dispatch', 'frame_completed']
        for label in ('match', 'mismatch', 'loss'):
            current = launch()
            try:
                if label == 'match':
                    before = call('get_state', {'groups':['cpu']})
                    revision = call('status', {})['capability_revision']
                    for invalid in ({**save, 'sha256':'0'*64}, {**save, 'path':str(root/'absent.mss')}):
                        response = mcp.request('tools/call', {'name':'debug','arguments':{
                            'operation':'record_window','known_capability_revision':revision,
                            'arguments':dict(origin='external_save_alignment',save_start=invalid,
                                             output_root=str(bundles),input_path=str(movie),frames=1,event_classes=classes)}})
                        assert response['result']['isError'], response
                        assert call('get_state', {'groups':['cpu']}) == before
                declared = {**save, 'alignment': {**anchor, 'x': anchor['x'] ^ 1}} if label == 'mismatch' else save
                if label == 'mismatch':
                    published = set(bundles.glob('capture-*'))
                    revision = call('status', {})['capability_revision']
                    response = mcp.request('tools/call', {'name':'debug','arguments':{
                        'operation':'record_window','known_capability_revision':revision,
                        'arguments':dict(origin='external_save_alignment',save_start=declared,
                                         output_root=str(bundles),input_path=str(movie),frames=1,event_classes=classes)}})
                    assert response['result']['isError'] and 'alignment_failed' in response['result']['structuredContent']['error']['message'], response
                    assert set(bundles.glob('capture-*')) == published
                    continue
                result = capture(origin='external_save_alignment', save_start=declared, event_classes=classes,
                                 **({'limits': {'max_events': 20}} if label == 'loss' else {}))
                check = subprocess.run([args.cli, 'verify-instruction-trace', result['bundle_path'],
                                       '--manifest-sha256', result['manifest_sha256']], capture_output=True)
                if label == 'match':
                    assert check.returncode == 0, (result, check.stderr)
                    receipt = json.loads(check.stdout)
                    assert receipt['save_start'] == {k:v for k,v in save.items() if k != 'path'}
                    assert first_instruction(Path(result['bundle_path']), 'snes_cpu_dispatch') == anchor
                    assert receipt['producer_coverage']['first_ordinal'] == 0
                    assert (Path(result['bundle_path'])/'initial.state').read_bytes() == state.read_bytes()
                    (root/'receipt.json').write_bytes(check.stdout)
                    if args.campaign:
                        following = capture(origin="next_frame_boundary", event_classes=classes)
                        index = root / "index.jsonl"
                        scope = dict(origin="external_save_alignment", f_start=receipt["f_start"], f_end=receipt["f_end"] + 1)
                        index.write_text("\n".join(json.dumps(row) for row in [
                            scope, *[{key: window[key] for key in ("bundle_path", "manifest_sha256")}
                                     for window in (result, following)]]) + "\n")
                        campaign = json.loads(subprocess.check_output([args.cli, "verify-instruction-campaign", index]))
                        assert campaign["save_start"] == receipt["save_start"] and campaign["windows"] == 2
                        (root / "campaign-receipt.json").write_text(json.dumps(campaign, indent=2) + "\n")
                    with tempfile.TemporaryDirectory(dir=root) as scratch:
                        copy = Path(scratch)/Path(result['bundle_path']).name
                        shutil.copytree(result['bundle_path'], copy)
                        copied_state = copy/'initial.state'
                        copied_state.unlink()
                        def rejects():
                            check = subprocess.run([args.cli, 'verify-instruction-trace', copy,
                                                    '--manifest-sha256', result['manifest_sha256']], capture_output=True)
                            assert check.returncode != 0
                        rejects()
                        data = bytearray(state.read_bytes())
                        data[-1] ^= 1
                        copied_state.write_bytes(data)
                        rejects()
                else:
                    assert result['integrity'] != 'complete' and check.returncode != 0
                    if label == 'loss':
                        assert result['integrity'] == 'lossy' and result['cleanup']['hooks'] == 'released'
            finally:
                call('stop', {'launch_id': current})
    finally:
        mcp.close()


if __name__ == '__main__':
    main()
