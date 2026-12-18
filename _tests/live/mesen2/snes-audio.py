#!/usr/bin/env python3
"""Native SNES PCM evidence: silence, noise, pacing, host playback, and cleanup."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import time
import uuid
import wave

from support import ROOT, McpProcess, default_binary, read_runtime_record
from snes_spc_fixture import build_fixture


def cancel_recording(mcp, call, output, link, revision, phase):
    """Cancel after local admission starts or after the native audio sink opens."""
    before = set(output.iterdir())
    start = call('status')
    launch_id = start['runtime_instance']['launch_id']
    assert start['state'] == 'frozen' and start['launch_start']['headless']
    initial = read_runtime_record(link)
    assert initial['launch_id'] == launch_id and not initial.get('temporal_operation')
    assert initial['last_method'] == 'status'

    request_id = mcp.begin_request('tools/call', {
        'name': 'debug', 'arguments': {'operation': 'record_audio',
            'known_capability_revision': revision,
            'arguments': {'output_root': str(output), 'frames': 1000}}})
    try:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            marker = read_runtime_record(link)
            assert marker['launch_id'] == launch_id
            op = marker.get('temporal_operation')
            if op and op['state'] == 'active':
                if phase == 'admission':
                    break
                if (marker.get('last_method') == 'capture_audio'
                        and marker['lease']['refreshed_at_unix_ms'] >= marker['last_response_unix_ms']):
                    # The step refreshes the lease after the sink opens. Allow
                    # for dispatch at 50% speed, then require guest progress below.
                    time.sleep(1)
                    break
            time.sleep(0.002)
        else:
            raise AssertionError(f'no active audio request during {phase}')
    finally:
        cancelled = time.monotonic()
        mcp.notify('notifications/cancelled', {
            'requestId': request_id, 'reason': f'audio witness {phase}'})

    # Cancellation may suppress the original response. A frozen status can also
    # coexist with a quarantined lease, so require both release and a real step.
    while True:
        try:
            end = call('status')
            break
        except RuntimeError as error:
            if 'busy' not in str(error).lower() or time.monotonic() - cancelled >= 10:
                raise
            time.sleep(0.05)
    elapsed = time.monotonic() - cancelled
    assert end['runtime_instance']['launch_id'] == launch_id and end['state'] == 'frozen'
    assert start['runtime_instance']['emulator_pid'] == end['runtime_instance']['emulator_pid']
    released = read_runtime_record(link)
    assert released['launch_id'] == launch_id and not released.get('temporal_operation')
    assert set(output.iterdir()) == before, 'cancelled recording published files'
    advanced = end['frame'] - start['frame']
    if phase == 'capture':
        assert 0 < advanced < 1000, f'expected a mid-capture cancellation, advanced {advanced} frames'
    else:
        assert advanced == 0 and marker['last_method'] == 'status', 'missed admission'
    step = call('step', dict(count=1, unit='instructions', cpu='main'))
    assert step['status'] == 'completed' and step['count'] == 1 and step['state'] == 'frozen'
    proof = dict(phase=phase, launch_id=launch_id, observed_method=marker['last_method'],
                 frames_advanced=advanced, seconds_to_status=elapsed)
    # The on-disk marker alone does not say whether an admission write happened.
    failure = released.get('last_failure')
    if failure and failure != initial.get('last_failure'):
        proof['observed_failure'] = {k: failure[k] for k in ('operation', 'kind', 'active')}
        assert failure['kind'] == 'cancelled' and not failure['active'], proof
    return proof


def main():
    if not __debug__:
        raise SystemExit('Enable Python assertions to run the witness')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--bin', type=Path, default=ROOT / 'target/release')
    parser.add_argument('--expected-build')
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, mode=0o700, exist_ok=False)
    build_fixture(out)
    output = out / 'captures'; output.mkdir()
    listener = socket.socket(); listener.bind(('127.0.0.1', 0))
    port = listener.getsockname()[1]; listener.close()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / 'home'), EMUCAP_BROKER='0',
        EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID=uuid.uuid4().hex)
    env.pop('MESEN_BIN', None)
    binary = args.bin.resolve() / 'emucap-mcp'
    mcp = McpProcess(binary, env, out / 'mcp.log')
    rows, recordings = [], []
    launch_id = None
    revision = None

    def call(method, params=None):
        result = mcp.tool(method, params or {})
        rows.append(dict(method=method, params=params, result=result))
        (out / 'requests.json').write_text(json.dumps(rows, indent=2))
        return result

    def debug(operation, **kwargs):
        return call('debug', dict(operation=operation, arguments=kwargs, known_capability_revision=revision))

    def record(**kwargs):
        result = debug('record_audio', output_root=str(output), frames=kwargs.pop('frames', 8), **kwargs)
        path = Path(result['output_path'])
        raw_manifest = (path / 'manifest.json').read_bytes()
        assert hashlib.sha256(raw_manifest).hexdigest() == result['manifest_sha256']
        manifest = json.loads(raw_manifest); audio = manifest['audio']
        with wave.open(str(path / 'audio.wav'), 'rb') as wav:
            assert wav.getnchannels() == 2 and wav.getsampwidth() == 2
            assert wav.getframerate() == audio['sample_rate']
            assert wav.getnframes() == audio['sample_frames']
            pcm = wav.readframes(wav.getnframes())
        assert len(pcm) == audio['payload_bytes'] == 4 * (manifest['clock']['end'] - manifest['clock']['start'])
        assert hashlib.sha256(pcm).hexdigest() == audio['payload_sha256']
        assert hashlib.sha256((path / 'audio.wav').read_bytes()).hexdigest() == audio['file_sha256']
        assert manifest['producer']['launch_id'] == launch_id
        assert manifest['producer']['build'] == boot['server_build']
        assert 'session_token' not in manifest['producer']
        assert call('status')['state'] == 'frozen'
        recordings.append(result)
        return result, pcm

    def load_noise():
        loaded = call('load_state', {'path':str(out / 'noise.mss')})
        assert loaded['state'] == 'frozen'

    def restore():
        call('step',dict(count=1,unit='instructions',cpu='main'))
        load_noise()

    def stop():
        stopped = call('stop', {'launch_id': launch_id})
        assert stopped['stopped'] and stopped['launch_id'] == launch_id
        assert stopped['runtime_instance']['process_state'] == 'exited'

    try:
        mcp.initialize()
        boot = call('bootstrap')
        if args.expected_build:
            assert boot['server_build'] == args.expected_build
        assert call('launch_plan', dict(content_path=str(out/'fixture.sfc'), system='snes'))['ready_to_launch']
        launched = call('launch', dict(content_path=str(out/'fixture.sfc'), system='snes',
            name='snes-audio-witness', display=False, sound=False, start_frozen=True))
        launch_id = launched['launch_id']
        status = call('status')
        assert status['launch_start']['headless'] and status['state'] == 'frozen'
        assert status['server_build'] == status['emulator_build'] == boot['server_build']
        assert status['runtime_instance']['launch_id'] == launch_id
        revision = call('debug', {'operation':'describe'})['capability_revision']
        assert status['contracts']['state'] == 'validated', status['contracts']
        assert 'record_audio' in status['methods']
        call('step', dict(count=6, unit='frames'))
        silent, pcm = record()
        assert silent['status'] == 'completed' and len(pcm) > 0 and not any(pcm)

        # A looping silent BRR source keeps voice 0 alive; the DSP noise source supplies audio.
        call('write_memory',dict(memory_type='spcRam',address=0x2000,hex='00210021'))
        call('write_memory',dict(memory_type='spcRam',address=0x2100,hex='030000000000000000'))
        for reg,value in [(0x00,127),(0x01,127),(0x02,0),(0x03,16),(0x04,0),
                (0x05,0),(0x07,127),(0x0c,127),(0x1c,127),(0x2c,0),(0x3c,0),
                (0x5d,0x20),(0x2d,0),(0x3d,1),(0x4d,0),(0x5c,0),(0x6c,0x3f),(0x4c,1)]:
            call('write_memory',dict(memory_type='spcDspRegisters',address=reg,hex=f'{value:02x}'))
        call('step',dict(count=4,unit='frames'))
        call('step',dict(count=1,unit='instructions',cpu='main'))
        call('save_state',dict(path=str(out/'noise.mss'),snapshot_key='audio-noise'))

        payloads = []
        for policy in [dict(mode='limited',percent=100),dict(mode='limited',percent=200),dict(mode='unlimited')]:
            restore(); debug('execution_speed',**policy)
            result,pcm = record()
            assert result['status'] == 'completed' and any(pcm)
            payloads.append(pcm)
        assert all(p == payloads[0] for p in payloads), 'pacing changed guest PCM'
        restore()
        partial,_ = record(max_sample_frames=16)
        assert partial['status']=='interrupted' and partial['manifest']['sink_outcome']=='budget_exhausted'
        assert partial['manifest']['audio']['sample_frames']==16

        restore()
        call('set_breakpoint',dict(kind='write',memory_type='spcRam',start=0x20,end=0x20,pause_on_hit=True))
        partial,_ = record()
        assert partial['status']=='interrupted' and partial['manifest']['progress']['reason']=='breakpoint'
        call('clear_all_breakpoints'); call('poll_events')
        link = out / 'home' / 'sessions' / str(port) / 'generations' / launch_id / 'link.json'
        cancellations = []
        for phase in ('admission', 'capture'):
            restore()
            debug('execution_speed', mode='limited', percent=50)
            proof = cancel_recording(mcp, call, output, link, revision, phase)
            load_noise()  # cancel_recording already proved a successful step.
            debug('execution_speed', mode='unlimited')
            result, pcm = record()
            assert result['status'] == 'completed' and pcm == payloads[0]
            proof['pcm_sha256'] = hashlib.sha256(pcm).hexdigest()
            cancellations.append(proof)
            print(phase, proof, flush=True)

        stop(); launch_id=None
        launched=call('launch',dict(content_path=str(out/'fixture.sfc'),system='snes',
            name='snes-audio-playback-witness',display=False,sound=True,start_frozen=True))
        launch_id = launched['launch_id']
        playback = call('status')
        assert playback['launch_start']['headless'] and playback['runtime_instance']['launch_id'] == launch_id
        assert playback['server_build'] == playback['emulator_build'] == boot['server_build']
        revision = call('debug', {'operation':'describe'})['capability_revision']
        restore()
        debug('execution_speed', mode='unlimited')
        result,pcm=record(); assert result['status']=='completed' and pcm==payloads[0], 'host playback changed PCM'
        hashes={str(p.relative_to(ROOT)) if p.is_relative_to(ROOT) else p.name:hashlib.sha256(p.read_bytes()).hexdigest()
            for p in [default_binary(),binary,ROOT/'adapters/mesen2/emucap_control.lua',out/'fixture.sfc']}
        stop(); launch_id=None
        (out/'result.json').write_text(json.dumps(dict(passed=True, hashes=hashes, recordings=recordings,
            cancellations=cancellations, build=boot['server_build']), indent=2))
    finally:
        try:
            if launch_id: stop()
        finally:
            mcp.close()


if __name__ == '__main__':
    main()
