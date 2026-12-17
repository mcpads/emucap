#!/usr/bin/env python3
"""Verify observed first-M1 bytes after a mapper switch and a native machine restore."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from processor_clock import ROOT, Witness, free_port
from z80_recording import FENCE, PROFILES, campaign

CLASS = 'msx_z80_cartridge_instruction'
TARGET = 0x6120
LOOP = 0x4011


def make_cart(path):
    rom = bytearray(65536)
    rom[:4] = b'AB\x10\x40'
    code = bytes.fromhex('f3 3e 01 32 00 68 cd 20 61 32 a0 d1 '
                         '3e 04 32 00 68 cd 20 61 32 a1 d1 c3 11 40')
    rom[16:16+len(code)] = code
    for bank, operand in ((1, 0x35), (4, 0x72)):
        offset = bank * 8192 + 0x120
        rom[offset:offset+3] = bytes((0x3e, operand, 0xc9))
    path.write_bytes(rom)


def verify(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    media = args.media.resolve() if args.media else out/'banks.rom'
    if not args.media:
        make_cart(media)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out/'home'),
               EMUCAP_REPO_ROOT=str(ROOT))
    if args.firmware:
        env['EMUCAP_OPENMSX_FIRMWARE'] = str(args.firmware.resolve())
    binaries = Path(os.environ.get('EMUCAP_TEST_BIN_DIR', ROOT/'target/release'))
    w = Witness(out, env, binaries/'emucap-mcp')
    cli = binaries/'emucap'
    launch = None
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch', dict(system=args.system, content_path=str(media), display=False, sound=False))
        status = w.call('status')
        assert CLASS in {x['id'] for x in status['recording_capability']['event_classes']}
        if status['state'] != 'frozen':
            w.call('pause')
        entry = int.from_bytes(media.read_bytes()[2:4], 'little') if args.media else LOOP
        if args.start_frame is not None:
            assert args.media and args.start_frame > 1
            native_frame = w.call('status')['recording']['frame']
            # capture() advances once after the save to acquire a retained native fence.
            advance = args.start_frame - 1 - native_frame
            assert advance > 0, (native_frame, args.start_frame)
            w.call('step',dict(unit='frames',count=advance))
        else:
            bp = w.call('set_breakpoint', dict(kind='exec',memory_type='memory',start=entry,end=entry,pause_on_hit=True))
            for _ in range(8):
                if w.call('step', dict(unit='frames',count=500)).get('reason') == 'breakpoint':
                    break
            hit, = w.call('poll_events')['events']
            assert hit['pc'] == entry
            w.call('clear_breakpoint',dict(id=bp['id']))
            w.call('step', dict(unit='frames',count=args.settle_frames))
        if not args.media:
            assert w.call('read_memory',dict(memory_type='memory',address=0xd1a0,length=2))['hex'].lower() == '3572'
        save = str(out/'mapped.state')
        w.call('save_state',dict(path=save))
        base = out/'bundles'
        base.mkdir()
        target = None if args.media else TARGET
        def capture(label, parts):
            nonlocal target
            w.call('step',dict(unit='frames',count=1))
            refs = []
            for frames in parts:
                refs.append(w.call('debug',dict(operation='record_window', known_capability_revision=status['capability_revision'],
                    arguments=dict(frames=frames,origin='next_frame_boundary',output_root=str(base),
                        event_classes=['frame_boundary',CLASS,FENCE,'frame_completed']))))
            checks = []
            stream = hashlib.sha256()
            for ref in refs:
                if target is None:
                    for segment in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
                        with segment.open() as events:
                            target = next((e['payload']['pc'] for e in map(json.loads,events)
                                           if e['class'] == CLASS and e['payload']['source_kind'] == 1), None)
                        if target is not None:
                            break
                    assert target is not None, "real title never fetched cartridge code in observed window"
                cmd = [cli,'lookup-msx-cart-fetch',ref['bundle_path'],'--manifest-sha256',ref['manifest_sha256'],
                       '--rom',str(media),'--address',str(target)]
                receipt = json.loads(subprocess.check_output(cmd))
                if not args.media:
                    assert [(r['mapper'], r['file_offset'],r['opcode']) for r in receipt['locations']] == [
                        ('ascii8',0x2120,0x3e),('ascii8',0x8120,0x3e)]
                checks.append(receipt)
                for segment in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
                    with segment.open() as events:
                        for line in events:
                            event=json.loads(line)
                            if event['class'] == CLASS:
                                payload=event['payload']
                                del payload['epoch'], payload['ordinal']
                                stream.update(json.dumps([event['frame'],event['clock'],payload],sort_keys=True).encode()+b'\n')
            return campaign(cli,out,label,refs),checks,stream.hexdigest()
        split,first,first_stream = capture('split',[1,1])
        w.call('load_state',dict(path=save))
        whole,second,second_stream = capture('whole',[2])
        assert first_stream == second_stream
        assert (split['f_start'], split['f_end'], split['instruction_records']) == (
            whole['f_start'], whole['f_end'], whole['instruction_records'])
        assert split['clock_epoch'] != whole['clock_epoch']
        wrong = bytearray(media.read_bytes())
        wrong[-1] ^= 1
        changed = out/'different.rom'
        changed.write_bytes(wrong)
        first_ref = json.loads((out/'split.jsonl').read_text().splitlines()[1])
        rejected = subprocess.run([cli,'lookup-msx-cart-fetch',first_ref['bundle_path'],'--manifest-sha256',
             first_ref['manifest_sha256'],'--rom',str(changed),'--address',str(entry)],capture_output=True)
        assert rejected.returncode != 0 and b'raw cartridge differs' in rejected.stderr
        assert sum(r['verified_cartridge_fetches'] for r in first) == second[0]['verified_cartridge_fetches'] > 0
        result = dict(machine=PROFILES[args.system], native=launch['host_build'], split=split,whole=whole,
                      first=first,second=second,first_m1_stream_sha256=first_stream)
        (out/'result.json').write_text(json.dumps(result,indent=2)+'\n')
    finally:
        try:
            if launch:
                w.call('stop',dict(launch_id=launch['launch_id']))
        finally:
            w.process.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system',choices=PROFILES,required=True)
    parser.add_argument('--media',type=Path)
    parser.add_argument('--start-frame',type=int,help='record a known native VDP interval from a cold launch')
    parser.add_argument('--settle-frames',type=int,default=1,help='VDP frames to advance after cartridge entry before saving')
    parser.add_argument('--firmware',type=Path)
    parser.add_argument('--output',type=Path,required=True)
    verify(parser.parse_args())
