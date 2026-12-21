#!/usr/bin/env python3
"""Verify SPC700 registers, dispatch ordinals and a two-window campaign through managed MCP."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess

from snes_spc_fixture import build_fixture
from support import McpProcess, ROOT, default_binary

DISPATCH = 'snes_spc_dispatch'
FENCE = 'snes_spc_instruction_counter_fence'
CLASSES = ['frame_boundary', FENCE, DISPATCH, 'frame_completed']


def dispatch_digest(events):
    digest = hashlib.sha256()
    for event in events:
        payload = dict(event['payload'])
        payload.pop('ordinal')  # relative to each window; absolute endpoint counts are compared separately
        digest.update((json.dumps([event['clock']['tick'], payload], sort_keys=True, separators=(',', ':')) + '\n').encode())
    return digest.hexdigest()


def qualify(output, binary, cli, server, repeatable, stopped):
    output.mkdir(parents=True, exist_ok=False)
    build_fixture(output, stopped=stopped)
    bundles = output/'bundles'
    bundles.mkdir()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(output/'home'),
               EMUCAP_REPO_ROOT=os.getenv('EMUCAP_REPO_ROOT', str(ROOT)))
    if binary is None:
        env.pop('MESEN_BIN', None)
        binary = default_binary().resolve(strict=True)
    else:
        env['MESEN_BIN'] = str(binary)
    mcp = McpProcess(server, env, output/'mcp.log')
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        params = dict(system='snes', content_path=str(output/'fixture.sfc'), start_frozen=True,
                      name='spc-recording', sound=False, display=False)
        if repeatable:
            params['execution_profile'] = 'repeatable'
        launch = mcp.tool('launch', params)
        try:
            assert Path(launch['binary']).resolve() == binary
            runs = []
            decoded = []
            ordered_events = []
            endpoints = []
            status = mcp.tool('status', {})
            for invalid in (CLASSES + ['snes_cpu_dispatch', 'snes_instruction_counter_fence'],
                            CLASSES + ['snes_cpu_instruction'],
                            [c for c in CLASSES if c != FENCE]):
                response = mcp.request('tools/call', {'name':'debug','arguments':dict(
                    operation='record_window', known_capability_revision=status['capability_revision'],
                    arguments=dict(origin='reset_release', frames=1, output_root=str(bundles), event_classes=invalid))})
                assert response['result']['isError'], response
            assert not list(bundles.glob('capture-*'))
            if stopped:
                failed = mcp.tool('debug', dict(operation='record_window',
                    known_capability_revision=status['capability_revision'], arguments=dict(origin='reset_release',
                    frames=1, output_root=str(bundles), event_classes=CLASSES, limits={'max_events':4})), timeout=240)
                manifest = json.loads((Path(failed['bundle_path'])/'manifest.json').read_bytes())
                assert manifest['terminal']['integrity'] == 'lossy' and manifest['cleanup']['hooks'] == 'released'
                assert subprocess.run([cli,'verify-instruction-trace',failed['bundle_path'],'--manifest-sha256',
                       failed['manifest_sha256']],capture_output=True).returncode
            for origin in ['reset_release', 'next_frame_boundary']:
                status = mcp.tool('status', {})
                assert set(CLASSES) <= {e['id'] for e in status['recording_capability']['event_classes']}
                request = dict(origin=origin, frames=1, event_classes=CLASSES, output_root=str(bundles))
                run = mcp.tool('debug', dict(operation='record_window',
                               known_capability_revision=status['capability_revision'], arguments=request), timeout=240)
                bundle = Path(run['bundle_path'])
                manifest = json.loads((bundle/'manifest.json').read_bytes())
                assert manifest['terminal']['integrity'] == 'complete' and manifest['cleanup']['hooks'] == 'released', manifest['terminal']
                receipt = json.loads(subprocess.check_output([cli, 'verify-instruction-trace', bundle,
                                     '--manifest-sha256', run['manifest_sha256']]))
                events = [json.loads(line) for path in sorted((bundle/'events').glob('*.ndjson'))
                          for line in path.read_bytes().splitlines()]
                dispatch = [e for e in events if e['class'] == DISPATCH]
                fences = [e for e in events if e['class'] == FENCE]
                assert len(fences) == 2 and not fences[0]['payload']['closing'] and fences[1]['payload']['closing']
                gates = [(e['payload']['native_count'], e['clock']['tick'], e['payload']['epoch']) for e in fences]
                assert gates[1][0] - gates[0][0] == len(dispatch) == receipt['instruction_records']
                assert [e['payload']['ordinal'] for e in dispatch] == list(range(len(dispatch)))
                assert all(e['clock']['domain'] == 'snes.spc700_cycle' for e in dispatch + fences)
                if stopped and origin == "next_frame_boundary":
                    # STOP suppresses dispatch while the SPC scheduler continues its clock.
                    assert not dispatch and gates[0][0] == gates[1][0] and gates[0][2] == gates[1][2], gates
                    assert gates[1][1] > gates[0][1], gates
                endpoints.append(gates)
                decoded.extend(e['payload'] for e in dispatch)
                ordered_events.extend(dispatch)
                runs.append(run)
            assert endpoints[0][1] == endpoints[1][0], endpoints
            first = decoded[0]
            assert (first['pc'],first['opcode'],first['a'],first['x'],first['y'],first['sp'],first['psw']) == (
                0xffc0, 0xcd, 0, 0, 0, 0xff, 0), first
            assert (decoded[1]['pc'],decoded[1]['x'],decoded[1]['sp']) == (0xffc2,0xef,0xff)
            addresses = [p['pc'] for p in decoded]
            offset = addresses.index(0x0400)
            assert [(p['pc'],p['opcode']) for p in decoded[offset:offset+3]] == [
                (0x0400,0xe8),(0x0402,0x8f),(0x0405,0xff if stopped else 0xc4)]
            assert decoded[offset+1]['a'] == decoded[offset+2]['a'] == 0x11
            index = output/'campaign.jsonl'
            first_bundle = json.loads((Path(runs[0]['bundle_path'])/'manifest.json').read_bytes())
            start = first_bundle['scope']['f_start']
            index.write_text('\n'.join(json.dumps(row) for row in [
                dict(origin='reset_release', f_start=start, f_end=start+2),
                *[{k:r[k] for k in ('bundle_path','manifest_sha256')} for r in runs]])+'\n')
            receipt = json.loads(subprocess.check_output([cli, 'verify-instruction-campaign', index]))
            assert receipt['windows'] == 2 and receipt['cpu'] == 'spc700'
            assert receipt['instruction_records'] == len(decoded)
            whole = None
            if repeatable and not stopped:
                mcp.tool('stop', {'launch_id': launch['launch_id']})
                launch = mcp.tool('launch', params)
                status = mcp.tool('status', {})
                reference = mcp.tool('debug', dict(operation='record_window',
                    known_capability_revision=status['capability_revision'], arguments=dict(origin='reset_release',
                    frames=2, output_root=str(bundles), event_classes=CLASSES)), timeout=240)
                path = Path(reference['bundle_path'])
                reference_receipt = json.loads(subprocess.check_output([cli, 'verify-instruction-trace', path,
                        '--manifest-sha256', reference['manifest_sha256']]))
                records = [json.loads(line) for member in sorted((path/'events').glob('*.ndjson'))
                           for line in member.read_bytes().splitlines()]
                gates = [(e['payload']['native_count'], e['clock']['tick'], e['payload']['epoch'])
                         for e in records if e['class'] == FENCE]
                whole = dict(endpoints=gates, dispatch_sha256=dispatch_digest(e for e in records if e['class'] == DISPATCH),
                             instruction_records=reference_receipt['instruction_records'], manifest_sha256=reference['manifest_sha256'])
                assert gates == [endpoints[0][0], endpoints[-1][1]], (gates, endpoints)
                assert whole['instruction_records'] == len(decoded)
                assert whole['dispatch_sha256'] == dispatch_digest(ordered_events)
            (output/'result.json').write_text(json.dumps(dict(campaign=receipt, endpoints=endpoints,
                 dispatch_sha256=dispatch_digest(ordered_events), uninterrupted_reference=whole,
                 first=first, observed_upload=decoded[offset:offset+3], stopped=stopped, repeatable_profile=repeatable,
                 native_build=json.loads((binary.parent/'emucap-mesen-build.json').read_text()),
                 rom_sha256=hashlib.sha256((output/'fixture.sfc').read_bytes()).hexdigest()),indent=2)+'\n')
        finally:
            mcp.tool('stop', {'launch_id': launch['launch_id']})
    finally:
        mcp.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--cli', type=Path, default=ROOT/'target/release/emucap')
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--repeatable', action='store_true')
    parser.add_argument('--stopped', action='store_true')
    args = parser.parse_args()
    qualify(args.output.resolve(), args.binary.resolve(strict=True) if args.binary else None, args.cli.resolve(strict=True),
            args.mcp.resolve(strict=True), args.repeatable, args.stopped)
