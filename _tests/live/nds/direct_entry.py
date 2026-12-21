#!/usr/bin/env python3
"""Capture both cartridge entry instructions before the first completed DS VBlank."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

from dispatch_recording import generated_rom
from processor_clock import ROOT, Witness, cartridge, free_port

OP = 'nds_scheduler_instruction'
LAUNCH = 'nds_scheduler_launch_fence'


def run(args, out, content, parts, edit=False, expected_matches=(True, True)):
    out.mkdir(parents=True, exist_ok=False)
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out/'home'), EMUCAP_PORT=str(free_port()),
               EMUCAP_REPO_ROOT=str(ROOT))
    if args.binary:
        env['EMUCAP_DESMUME_BIN'] = str(args.binary.resolve())
    w = Witness(out, env, args.bin_dir/'emucap-mcp')
    launch = None
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch',dict(system='nds',content_path=str(content),start_frozen=True,display=False,sound=False))
        assert launch.get('launched') and launch.get('launch_id'), launch
        status = w.call('status')
        entry = status['launch_start']
        assert status['state'] == 'frozen' and entry['controlled'] and entry['global_ordinal'] == 0
        assert 'launch_first_instruction' in status['recording_capability']['origins']
        compared = {}
        with content.open('rb') as rom:
            header = rom.read(0x40)
            for index,cpu in enumerate(('arm9','arm7')):
                offset, raw_pc, dest, size = struct.unpack_from('<4I',header,0x20+16*index)
                pc, width = entry[cpu+'_entry_pc'],entry[cpu+'_entry_width']
                assert pc == raw_pc & ~1 and width == (2 if raw_pc & 1 else 4)
                compared[cpu] = None
                if 0 <= pc-dest <= size-width:
                    candidate = offset + pc - dest
                    rom.seek(candidate)
                    data = rom.read(width)
                    assert len(data)==width
                    compared[cpu]=dict(file_offset=candidate, raw_word=int.from_bytes(data,'little'),
                        observed_word=entry[cpu+'_entry_opcode'])
                if not args.content:
                    match = None if compared[cpu] is None else compared[cpu]['raw_word']==compared[cpu]['observed_word']
                    assert match is expected_matches[index], (cpu, compared[cpu])
        (out/'bundles').mkdir()
        def capture(origin, n, failure=False):
            fence = LAUNCH if origin=='launch_first_instruction' else OP+'_fence'
            ref,failed = w.call_result('debug',dict(operation='record_window',
                known_capability_revision=status['capability_revision'], arguments=dict(frames=n,origin=origin,
                event_classes=['frame_boundary',OP,fence,'frame_completed'],output_root=str(out/'bundles'),
                limits=dict(max_host_ms=120000))))
            if failure:
                assert failed or ref.get('integrity') in ('unverifiable','lossy'), ref
                return
            assert not failed and ref['integrity']=='complete', ref
            return {k:ref[k] for k in ('manifest_sha256','bundle_path')}
        save = str(out/'before-first.state')
        w.call('save_state',dict(path=save))
        if edit:
            if edit=='restore':
                w.call('load_state',dict(path=save))
            else:
                w.call('write_memory',dict(memory_type='arm7',address=entry['arm7_entry_pc'],
                       hex=entry['arm7_entry_opcode'].to_bytes(entry['arm7_entry_width'],'little').hex()))
            capture('launch_first_instruction',1,True)
            return
        stream = hashlib.sha256()
        counts = [0,0]
        refs = []
        for i,n in enumerate(parts):
            ref = capture('next_frame_boundary' if i else 'launch_first_instruction',n)
            refs.append(ref)
            for f in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
                with f.open() as events:
                    for event in map(json.loads,events):
                        if event['class'] != OP:
                            continue
                        payload=event['payload']
                        cpu=payload['cpu_id']
                        name=('arm9','arm7')[cpu]
                        assert payload['ordinal']==sum(counts) and payload['local_ordinal']==counts[cpu]
                        if not counts[cpu]:
                            assert [payload[k] for k in ('pc','opcode','width')] == [
                                entry[name+'_entry_'+k] for k in ('pc','opcode','width')]
                        counts[cpu]+=1
                        stream.update(json.dumps(payload,sort_keys=True,separators=(',',':')).encode()+b'\n')
        assert all(counts)
        index=out/'campaign.jsonl'
        header=dict(origin='launch_first_instruction',f_start=0,f_end=sum(parts))
        index.write_text(''.join(json.dumps(r)+'\n' for r in [header,*refs]))
        result=dict(server=status['server_build'],entry=entry,cartridge_header_comparison=compared,dispatches=counts,digest=stream.hexdigest(),refs=refs)
        (out/'result.json').write_text(json.dumps(result,indent=2)+'\n')
        if args.cli:
            subprocess.run([args.cli,'verify-instruction-campaign',index],stdout=subprocess.DEVNULL,check=True)
            def lookup(ref, rom, check=True):
                return subprocess.run([args.cli,'compare-nds-cartridge-entry',ref['bundle_path'],
                    '--manifest-sha256',ref['manifest_sha256'],'--rom',rom],capture_output=True,check=check)
            locations = json.loads(lookup(refs[0],content).stdout)
            for cpu, expected in compared.items():
                actual = locations[cpu]
                if expected is None:
                    assert actual['file_offset'] is None and actual['matches_image'] is None
                else:
                    assert (actual['file_offset'],actual['raw_opcode']) == (expected['file_offset'],expected['raw_word'])
                    assert actual['matches_image'] == (expected['observed_word']==expected['raw_word'])
            (out/'entry-image.json').write_text(json.dumps(locations,indent=2)+'\n')
            if len(parts)>1:
                assert lookup(refs[1],content,False).returncode != 0
                # Same header, file length and entry words, but different cartridge identity.
                changed=bytearray(content.read_bytes())
                changed[-1]^=1
                alternative=out/'different-image.nds'
                alternative.write_bytes(changed)
                assert lookup(refs[0],alternative,False).returncode != 0
        return result
    finally:
        try:
            if launch and launch.get('launch_id'): w.call('stop',dict(launch_id=launch['launch_id']))
        finally:
            w.process.close()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--bin-dir',type=Path,default=ROOT/'target/release')
    parser.add_argument('--cli',type=Path)
    parser.add_argument('--binary',type=Path)
    parser.add_argument('--content',type=Path)
    args=parser.parse_args()
    args.output=args.output.resolve()
    args.output.mkdir(parents=True,exist_ok=False)
    content=args.content.resolve() if args.content else args.output/'cartridge.nds'
    if args.content:
        run(args,args.output/'title',content,[1])
    else:
        generated_rom(content)
        split=run(args,args.output/'split',content,[1,1])
        whole=run(args,args.output/'whole',content,[2])
        assert split['dispatches']==whole['dispatches'] and split['digest']==whole['digest']
        for edit in ('restore','write'):
            run(args,args.output/edit,content,[],edit)

        # Each CPU starts in Thumb, then BX enters the existing ARM fixture.
        # Different registers give the two first fetched halfwords distinct values.
        raw=content.read_bytes()
        programs=[]
        for cpu,base in enumerate((0x02000000,0x03800000)):
            offset,_,_,size=struct.unpack_from('<4I',raw,0x20+cpu*16)
            thumb=struct.pack('<HHI',0x4800+(cpu<<8),0x4700+(cpu<<3),base+8)
            programs.append(thumb+raw[offset:offset+size])
        thumb_rom=args.output/'thumb.nds'
        cartridge(thumb_rom,programs,thumb_entries=(True,True))
        run(args,args.output/'thumb',thumb_rom,[1])

        # ARM7's four-byte load replaces ARM9's first word in shared main RAM.
        # ARM7 itself starts outside its load segment in code loaded by ARM9.
        base = 0x02000000
        arm9 = (struct.pack('<II',0xe1a00000,0xe1a00000) + programs[0][8:]).ljust(0x200,b'\0')
        shared_rom = args.output/'shared-boot.nds'
        cartridge(shared_rom,[arm9 + programs[1][8:],struct.pack('<I',0xea000000)],
                  load_addresses=(base,base),entry_addresses=(base,base+0x200))
        run(args,args.output/'shared-boot',shared_rom,[1],expected_matches=(False,None))
