#!/usr/bin/env python3
"""Check executable halt sites after warmup, re-arming and snapshot restoration."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port
from dolphin_frame_restore import runtime_binary


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def file_word(content, address):
    with content.open("rb") as stream:
        hdr = stream.read(256)
        if hdr[:4] == b"\x7fELF":
            assert hdr[4:6] == b"\x01\x02"  # ELF32, big-endian PowerPC
            phoff, = struct.unpack_from(">I", hdr, 28)
            stride, count = struct.unpack_from(">HH", hdr, 42)
            ranges = []
            for i in range(count):
                stream.seek(phoff + i * stride)
                kind, offset, vaddr, _, size = struct.unpack(">5I", stream.read(20))
                if kind == 1:
                    ranges.append((vaddr, offset, size))
        else:
            ranges = [(int.from_bytes(hdr[i+72:i+76], "big"), int.from_bytes(hdr[i:i+4], "big"),
                       int.from_bytes(hdr[i+144:i+148], "big")) for i in range(0, 28, 4)]
        (start, offset, _), = [r for r in ranges if r[0] <= address and address + 4 <= r[0] + r[2]]
        stream.seek(offset + address - start)
        return struct.unpack(">I", stream.read(4))[0]


def dispatch_witness(w, content, origin, addresses, expected_ticks, check_carry, out):
    revision = w.call("debug", {"operation": "describe"})["capability_revision"]

    def debug(op, **args):
        return w.call("debug", dict(operation=op, arguments=args, known_capability_revision=revision))

    def park(address):
        bp = w.call("set_breakpoint", dict(kind="exec", start=address, end=address,
                                           memory_type="main", pause_on_hit=True))
        assert w.call("step", {"count": 10, "unit": "frames"})["status"] == "interrupted"
        hit, = [e for e in w.call("poll_events")["events"] if e.get("breakpoint_id") == bp["id"]]
        assert hit["pc"] == address
        w.call("clear_breakpoint", {"id": bp["id"]})
        return hit

    first, last = addresses
    park(first)
    state = w.call("get_state")
    debug("set_trace", enabled=True)
    end = park(last)
    one = debug("get_trace", count=16)
    row, = one["trace"]
    assert row["ordinal"] == state["next_dispatch_ordinal"] == end["next_dispatch_ordinal"] - 1
    assert row["pc"] == first and row["opcode"] == file_word(content, first)
    assert row["physical_address"] == first - 0x80000000 and row["mapping"] == "bat"
    assert row["registers"] == state["state"] and row["clock"] == state["processor_observation"]["clock"]
    assert end["processor_observation"]["clock"]["value"] - row["clock"]["value"] == expected_ticks
    if check_carry:
        assert row["registers"]["cpu.r17"] == 0xffffffff
        assert row["registers"]["cpu.xer"] & 0x20000000 == 0
        assert end["registers"]["cpu.xer"] & 0x20000000 and end["registers"]["cpu.r15"] == 0
    assert one["overwritten"] == 0
    assert w.call("step", {"count": 1, "unit": "frames"})["status"] == "completed"
    dense = debug("get_trace", count=512)
    assert dense["overwritten"] > 0 and len(dense["trace"]) == dense["ring_capacity"] == 512
    assert [r["ordinal"] for r in dense["trace"]] == list(range(dense["next_dispatch_ordinal"]-512,
                                                                dense["next_dispatch_ordinal"]))
    ticks = [r["clock"]["value"] for r in dense["trace"]]
    assert ticks == sorted(ticks) and ticks[-1] > ticks[0]
    debug("set_trace", enabled=False)
    assert debug("get_trace", count=1)["trace"] == dense["trace"][-1:]
    w.call("load_state", {"path": str(origin)})
    restored = debug("get_trace", count=1)
    assert not restored["trace"] and restored["clock_epoch"] > one["clock_epoch"]
    (out / "dispatch.json").write_text(json.dumps(dict(one=one, end=end, dense=dense, restored=restored)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--content', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--system', choices=['wii', 'gamecube'], required=True)
    parser.add_argument('--cpu', type=int, choices=[0, 4, 5], required=True)
    parser.add_argument('--address', type=lambda value: int(value, 0), action='append', required=True)
    parser.add_argument('--display', action='store_true')
    parser.add_argument('--video-backend', help='Require this native graphics backend')
    parser.add_argument('--save-texture-cache', action='store_true',
                        help='Exercise native GPU readback during state capture')
    parser.add_argument('--adjacent-ticks', type=int,
                        help='Verify clock delta at two adjacent opcodes from the same saved origin')
    parser.add_argument("--dispatch", action="store_true", help="verify fetched bytes, address mapping and native ordinals")
    parser.add_argument("--carry", action="store_true", help="check the optional GameCube carry fixture")
    args = parser.parse_args()
    if args.carry and (args.system != "gamecube" or not args.dispatch):
        parser.error("--carry needs --system gamecube --dispatch")
    if args.dispatch and args.adjacent_ticks is None:
        parser.error("--dispatch requires --adjacent-ticks")
    if args.adjacent_ticks is not None and (args.cpu != 0 or len(args.address) != 2 or
            args.address[1] != args.address[0] + 4 or args.adjacent_ticks <= 0):
        parser.error('--adjacent-ticks requires Interpreter64 and two ordered adjacent addresses')
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    content = args.content.resolve(strict=True)
    port = free_port()
    home = out / 'home'
    cfg = out / 'native-profile/Dolphin.ini'
    cfg.parent.mkdir(parents=True)
    cfg.write_text(f'[Core]\nCPUCore = {args.cpu}\nCPUThread = False\nDSPHLE = True\nGPUDeterminismMode = auto\n')
    if args.video_backend:
        with cfg.open('a') as config:
            config.write(f'GFXBackend = {args.video_backend}\n')
    gfx_copy = out / 'graphics-config.ini'
    gfx_copy.write_text(f'[Settings]\nSaveTextureCacheToState = {args.save_texture_cache}\n')
    (cfg.parent / 'GFX.ini').write_bytes(gfx_copy.read_bytes())
    config_copy = out / 'native-config.ini'
    config_copy.write_text(cfg.read_text())
    inputs = [content, Path(__file__).resolve(), ROOT / '_tests/live/observation_speed.py',
              ROOT / '_tests/live/mesen2/support.py', ROOT / '_tests/live/dolphin_frame_restore.py',
              ROOT / 'target/release/emucap-mcp', ROOT / 'adapters/dolphin/upstream.lock', config_copy,
              gfx_copy]
    hashes = {str(p): sha(p) for p in inputs}
    w = Witness(out, dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT),
                         EMUCAP_EMU_HOME=str(home), EMUCAP_PORT=str(port),
                         EMUCAP_DOLPHIN_CONFIG_DIR=str(cfg.parent)))
    launch = None
    rows = []
    try:
        w.process.initialize()
        plan = w.call('launch_plan', {'content_path': str(content), 'system': args.system})
        assert plan['ready_to_launch'], plan
        launch = w.call('launch', {**plan['preferred_launcher']['args'],
                                  'display': args.display, 'sound': False})
        (out / 'launch.json').write_text(json.dumps(launch, indent=2))
        assert sha(launch['binary']) == sha(runtime_binary(launch))
        hashes[launch['binary']] = sha(launch['binary'])
        (out / 'producer.json').write_text(json.dumps(hashes, indent=2))
        w.call('pause')
        status = w.call('status')
        capability = status.get('processor_clock_capability')
        if args.cpu == 0:
            assert capability and capability['engine'] == 'Interpreter64', status
        else:
            assert capability is None, status
        w.speed({'mode': 'unlimited'})
        w.call('step', {'count': 120, 'unit': 'frames'})
        state = w.call('get_state', {'groups': ['cpu']})
        components = state['runtime_components']
        assert components['cpu_engine'] == {0: 'Interpreter64', 4: 'JITARM64', 5: 'Cached Interpreter'}[args.cpu]
        assert not components['dual_core']
        if args.video_backend:
            assert components['video_backend'] == args.video_backend, components
        shared_origin = out / 'common-origin.state'
        if args.adjacent_ticks is not None:
            w.call('save_state', {'path': str(shared_origin)})
        if args.dispatch:
            dispatch_witness(w, content, shared_origin, args.address, args.adjacent_ticks, args.carry, out)
        ticks = {}
        last_hit_epoch = None
        for address in args.address:
            for attempt in range(2):
                if args.adjacent_ticks is not None:
                    w.call('load_state', {'path': str(shared_origin)})
                bp = w.call('set_breakpoint', {'kind': 'exec', 'memory_type': 'main',
                            'start': address, 'end': address, 'pause_on_hit': True})
                result = w.call('step', {'count': 10, 'unit': 'frames'})
                state = w.call('get_state', {'groups': ['cpu']})
                row = {'address': address, 'attempt': attempt, 'breakpoint': bp,
                       'result': result, 'state': state}
                rows.append(row)
                (out / 'runs.json').write_text(json.dumps(rows, indent=2))
                assert result['status'] == 'interrupted' and result['reason'] == 'breakpoint', row
                assert state['state']['cpu.pc'] == address, row
                events = w.call('poll_events')
                matched = [e for e in events['events'] if e.get('breakpoint_id') == bp['id']]
                assert len(matched) == 1 and events.get('dropped', 0) == 0, events
                hit = matched[0]
                assert hit['pc'] == address and hit['registers'] == state['state']
                if args.dispatch:
                    for _ in range(12):
                        repeated = w.call('get_state', {'groups': ['cpu']})
                        assert repeated == state and 'processor_observation' in repeated, repeated
                if args.cpu == 0:
                    sample = state['processor_observation']
                    assert hit['processor_observation'] == sample and sample['pc'] == address, hit
                    assert sample['cpu'] == 'main' and sample['boundary'] == 'before_instruction'
                    clock = sample['clock']
                    assert clock['domain'] == 'dolphin.ppc_core_timing'
                    assert clock['unit'] == 'core_timing_tick' and clock['valid'] and clock['value'] > 0
                    assert sample['runtime_generation']
                    if last_hit_epoch is not None:
                        assert sample['clock_epoch'] > last_hit_epoch, sample
                    last_hit_epoch = sample['clock_epoch']
                    if args.adjacent_ticks is not None:
                        assert ticks.setdefault(address, clock['value']) == clock['value']
                else:
                    assert 'processor_observation' not in hit and 'processor_observation' not in state
                row['event'] = hit
                (out / 'runs.json').write_text(json.dumps(rows, indent=2))
                origin = out / f'{address:08x}-{attempt}.state'
                frame_before_save = w.call('status')['frame']
                w.call('save_state', {'path': str(origin)})
                assert w.call('get_state', {'groups': ['cpu']}) == state
                assert w.call('status')['frame'] == frame_before_save
                hashes[str(origin)] = sha(origin)
                w.call('clear_breakpoint', {'id': bp['id']})
                w.call('poll_events')
                advanced = w.call('step', {'count': 2, 'unit': 'frames'})
                assert advanced['status'] == 'completed', advanced
                w.call('load_state', {'path': str(origin)})
                restored = w.call('get_state', {'groups': ['cpu']})
                assert restored['state'] == state['state'], restored
                assert restored['runtime_components'] == state['runtime_components'], restored
                assert 'processor_observation' not in restored, restored
                resumed = w.call('step', {'count': 1, 'unit': 'instructions'})
                assert resumed['status'] == 'completed', resumed
                advanced = w.call('step', {'count': 2, 'unit': 'frames'})
                assert advanced['status'] == 'completed', advanced
                print(hex(address), attempt, 'passed', flush=True)
        (out / 'producer.json').write_text(json.dumps(hashes, indent=2))
        if args.adjacent_ticks is not None:
            assert ticks[args.address[1]] - ticks[args.address[0]] == args.adjacent_ticks, ticks
        (out / 'completed.json').write_text(json.dumps({'passed': True, 'cases': len(rows)}))
    finally:
        try:
            if launch:
                w.call('stop', {'launch_id': launch['launch_id']})
        finally:
            w.process.close()
    assert all(sha(p) == h for p, h in hashes.items()), 'producer inputs changed'
    assert subprocess.run(['ps', '-p', str(launch['pid'])], stdout=subprocess.DEVNULL).returncode != 0
    (out / 'audit.json').write_text(json.dumps({'inputs_unchanged': True, 'owned_process_absent': True}))


if __name__ == '__main__':
    main()
