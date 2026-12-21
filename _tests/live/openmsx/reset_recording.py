#!/usr/bin/env python3
"""Compare BIOS reset fetches, a split campaign and a restored, continuous run."""
import argparse
import hashlib
import json
import os
import shutil
from pathlib import Path
import subprocess

from z80_recording import PROFILES, ROOT, Witness, create_cartridge, free_port

RESET = 'msx_z80_reset_fence'
VDP = 'msx_z80_instruction_fence'


def reject_changed_entry(cli, out, ref, opcode):
    source = Path(ref['bundle_path'])
    dest = out/'changed-entry'/source.name
    shutil.copytree(source, dest)
    manifest_path = dest/'manifest.json'
    manifest = json.loads(manifest_path.read_text())
    member = next(m for m in manifest['members'] if m['role']=='events')
    path = dest/member['path']
    lines = path.read_bytes().splitlines(keepends=True)
    for i, line in enumerate(lines):
        event = json.loads(line)
        if event['class'] == opcode:
            assert event['payload']['pc'] == event['payload']['ordinal'] == 0
            event['payload']['pc'] = 1
            lines[i] = json.dumps(event,separators=(',',':')).encode()+b'\n'
            break
    else:
        raise AssertionError('no Z80 instruction')
    events = b''.join(lines)
    path.write_bytes(events)
    member['bytes'] = manifest['counters']['bytes'] = len(events)
    member['sha256'] = hashlib.sha256(events).hexdigest()
    raw = json.dumps(manifest,separators=(',',':')).encode()
    manifest_path.write_bytes(raw)
    proc = subprocess.run([cli,'verify-instruction-trace',dest,'--manifest-sha256',
        hashlib.sha256(raw).hexdigest()],capture_output=True,text=True)
    assert proc.returncode and any(error in proc.stderr for error in (
        'first Z80 instruction disagrees', 'main BIOS fetch disagrees')), proc.stderr


def capture_cartridge_handoff(capture, bins, out, content, max_frames, reset_opcode):
    """Keep every dispatch from reset through the first M1 supplied by the cartridge."""
    image = content.read_bytes()
    if image[:2] != b'AB' or len(image) < 16:
        raise ValueError('handoff witness requires an MSX cartridge header at file offset zero')
    entry = int.from_bytes(image[2:4], 'little')
    refs = []
    frame = 0
    while frame < max_frames:
        count = min(4, max_frames-frame)
        ref, failed = capture('reset_release' if frame==0 else 'next_frame_boundary',
                              RESET if frame==0 else VDP,count,limits=dict(max_host_ms=30000))
        assert not failed and ref['integrity']=='complete',ref
        refs.append({k:ref[k] for k in ('bundle_path','manifest_sha256')})
        frame += count
        path = out/'handoff.jsonl'
        index = [dict(origin='reset_release',f_start=0,f_end=frame),*refs]
        path.write_text(''.join(json.dumps(r)+'\n' for r in index))
        for segment in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
            with segment.open() as rows:
                for event in map(json.loads,rows):
                    payload=event['payload']
                    if event['class'] != 'msx_z80_cartridge_instruction':
                        continue
                    if len(refs) == 1 and payload['ordinal'] == 0:
                        assert (payload['pc'], payload['opcode']) == (0, reset_opcode), payload
                    if payload['source_kind'] != 1:
                        continue
                    offset = payload['rom_offset']
                    assert payload['pc'] == entry, (entry, payload)
                    assert 0 <= offset < len(image) and image[offset] == payload['opcode'], payload
                    campaign=json.loads(subprocess.check_output([bins/'emucap','verify-instruction-campaign',path]))
                    lookup=json.loads(subprocess.check_output([bins/'emucap','lookup-msx-cart-fetch',ref['bundle_path'],
                        '--manifest-sha256',ref['manifest_sha256'],'--rom',content,'--address',hex(entry)]))
                    assert any(loc['file_offset'] == offset and loc['opcode'] == image[offset]
                               for loc in lookup['locations']), lookup
                    return dict(first_cartridge_instruction=event,verified_frames=frame,windows=len(refs),
                                campaign=campaign,entry_lookup=lookup)
    raise AssertionError(f'cartridge entry not reached in {frame} frames')


def run(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    content = args.media.resolve() if args.media else out/'reset.rom'
    if not args.media:
        create_cartridge(content)
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out/'home'), EMUCAP_PORT=str(free_port()),
               EMUCAP_REPO_ROOT=str(ROOT))
    if args.binary:
        env['EMUCAP_OPENMSX_BIN'] = str(args.binary.resolve())
    if args.firmware:
        env['EMUCAP_OPENMSX_FIRMWARE'] = str(args.firmware.resolve())
    bins = args.bin_dir.resolve()
    w = Witness(out,env,bins/'emucap-mcp')
    launch = None
    opcode = 'msx_z80_'+('cartridge_' if args.handoff_frames else args.view)+'instruction'
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch',dict(system=args.system,content_path=str(content),display=False,sound=False))
        assert launch.get('launched'),launch
        status = w.call('status')
        assert 'reset_release' in status['recording_capability']['origins']
        if status['state'] != 'frozen':
            w.call('pause')
        w.call('step',dict(unit='frames',count=2))
        state = str(out/'before-reset.state')
        w.call('save_state', dict(path=state))
        bundles=out/'bundles'
        bundles.mkdir()
        def capture(origin,fence,frames=1,**options):
            return w.call_result('debug',dict(operation='record_window',
                known_capability_revision=status['capability_revision'],arguments=dict(
                frames=frames,origin=origin,event_classes=['frame_boundary',opcode,fence,'frame_completed'],
                output_root=str(bundles),**options)))
        # Independently read the BIOS byte and architectural PC at a frozen reset.
        w.call('reset')
        cpu = w.call('get_state')['state']
        assert cpu['PC'] == 0 and cpu['SP'] == 65535
        mem = w.call('read_memory', dict(memory_type='memory',address=0,length=1))
        first_byte = bytes.fromhex(mem['hex'])[0]
        if args.handoff_frames:
            w.call('load_state',dict(path=state))
            handoff = capture_cartridge_handoff(capture, bins, out, content, args.handoff_frames, first_byte)
            if not args.media:
                first = handoff['first_cartridge_instruction']['payload']
                assert (first['pc'], first['rom_offset'], first['opcode']) == (0x4010, 0x10, 0xf3)
            (out/'result.json').write_text(json.dumps(dict(system=args.system,server=status['server_build'],
                observed_reset_opcode=first_byte,**handoff),indent=2)+'\n')
            return
        def play(label,parts):
            w.call('load_state',dict(path=state))
            refs = []
            digest = hashlib.sha256()
            count = 0
            first = None
            for index,n in enumerate(parts):
                ref,failed = capture('reset_release' if index==0 else 'next_frame_boundary',RESET if index==0 else VDP,n)
                assert not failed and ref['integrity']=='complete',ref
                refs.append({k:ref[k] for k in ('bundle_path','manifest_sha256')})
                for p in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
                    for e in map(json.loads,p.open()):
                        if e['class']!=opcode:
                            continue
                        payload=dict(e['payload'])
                        del payload['epoch']
                        assert payload['ordinal']==count
                        if count==0:
                            assert payload['pc']==0 and payload['opcode']==first_byte, payload
                            first=dict(pc=payload['pc'],opcode=first_byte,tick=e['clock']['tick'])
                        count+=1
                        digest.update(json.dumps([e['clock']['tick'],payload],sort_keys=True,separators=(',',':')).encode()+b'\n')
            assert first is not None
            campaign = out/(label+'.jsonl')
            campaign.write_text(''.join(json.dumps(r)+'\n' for r in [
                dict(origin='reset_release',f_start=0,f_end=sum(parts)),*refs]))
            subprocess.run([bins/'emucap','verify-instruction-campaign',campaign],check=True,stdout=subprocess.DEVNULL)
            result = dict(first=first,count=count,digest=digest.hexdigest(),refs=refs)
            if args.bios:
                receipt = json.loads(subprocess.check_output([
                    bins/'emucap', 'lookup-msx-main-bios-fetch', refs[0]['bundle_path'],
                    '--manifest-sha256', refs[0]['manifest_sha256'], '--bios', args.bios,
                    '--address', '0',
                ]))
                assert receipt['occurrences'] >= 1 and receipt['file_offset'] == 0
                assert receipt['opcode'] == first_byte and receipt['verified_main_bios_fetches'] > 0
                result['bios'] = receipt
            return result
        for origin,wrong in [('next_frame_boundary',RESET),('reset_release',VDP)]:
            ref,failed=capture(origin,wrong)
            assert failed or ref.get('integrity')!='complete',ref
        split,whole = play('split',[1,1]),play('whole',[2])
        assert split['digest']==whole['digest'] and split['count']==whole['count']
        reject_changed_entry(bins/'emucap',out,split['refs'][0],opcode)
        if args.bios:
            ref = split['refs'][0]
            different = out/'changed-main-bios.rom'
            mutated = bytearray(args.bios.read_bytes())
            mutated[-1] ^= 1
            different.write_bytes(mutated)
            check = subprocess.run([bins/'emucap', 'lookup-msx-main-bios-fetch', ref['bundle_path'],
                '--manifest-sha256', ref['manifest_sha256'], '--bios', different, '--address', '0'],
                capture_output=True, text=True)
            assert check.returncode != 0 and 'differs from the pinned machine image' in check.stderr

        ref,failed = capture('reset_release',RESET,limits=dict(max_events=4))
        assert failed or ref['integrity']!='complete'
        assert subprocess.run([bins/'emucap','verify-instruction-trace',ref['bundle_path'],
            '--manifest-sha256',ref['manifest_sha256']],capture_output=True).returncode != 0
        (out/'result.json').write_text(json.dumps(dict(system=args.system,server=status['server_build'],
            split=split,continuous=whole,bounded=ref),indent=2)+'\n')
    finally:
        try:
            if launch and launch.get('launch_id'):
                w.call('stop',dict(launch_id=launch['launch_id']))
        finally:
            w.process.close()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--system',choices=PROFILES,required=True)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--bin-dir',type=Path,default=ROOT/'target/release')
    p.add_argument('--binary',type=Path)
    p.add_argument('--firmware',type=Path)
    p.add_argument('--view',choices=['','slot_','cartridge_','main_bios_'],default='slot_')
    p.add_argument('--handoff-frames',type=int,help='retain successive windows until cartridge INIT executes, up to this frame bound')
    p.add_argument('--media', type=Path, help='use a cartridge with an AB header at offset zero for the INIT handoff')
    p.add_argument('--bios', type=Path, help='original main BIOS file for the main_bios_ view')
    args = p.parse_args()
    if (args.view == 'main_bios_') != bool(args.bios) or (args.bios and args.handoff_frames):
        p.error('--bios requires the main_bios_ reset window view and its original image')
    if args.media and not args.handoff_frames:
        p.error('--media requires --handoff-frames')
    run(args)
