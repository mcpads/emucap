#!/usr/bin/env python3
"""Verify actual MAME audiovisual CPU dispatch order and interleaved sound-latch events."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import subprocess
import zipfile

from neogeo_recording import BIOS, ROOT, reference_regions
from neogeo_sound_recording import run, disc_program

OP = 'neogeo_scheduler_instruction'
FENCE = OP + '_fence'
LATCH = 'neogeo_sound_latch'
CLASSES = ['frame_boundary', OP, FENCE, LATCH, LATCH+'_fence', 'frame_completed']


def inspect(args, member, media):
    directory = Path(member['bundle_path'])
    proof = json.loads(subprocess.check_output([args.bin/'emucap','verify-instruction-trace',directory,
                                               '--manifest-sha256',member['manifest_sha256']]))
    program, regions, sm1 = media
    cpus = [0, 0]
    media_hits = [0, 0]
    operations = Counter()
    markers = []
    changes = 0
    last_owner = None
    digest = hashlib.sha256()
    def emit(values):
        digest.update(json.dumps(values,sort_keys=True,separators=(',',':')).encode()+b'\n')
    for segment in sorted((directory/'events').glob('*.ndjson')):
        for line in segment.open():
            event = json.loads(line)
            row = event['payload']
            tick = event['clock']['tick']
            if event['class'] == FENCE:
                markers.append([tick,row])
            elif event['class'] == LATCH:
                begin = markers[0][1]
                operations[(row['actor'],row['channel'],row['operation'])] += 1
                emit(['latch', tick-begin['ordinal'],row['sequence']-begin['latch_count'],row['actor'],row['channel'],row['operation'],row['value']])
            elif event['class'] == OP:
                begin = markers[0][1]
                cpu, pc, op = row['cpu_id'], row['pc'], row['opcode']
                lane = ['m68k','z80'][cpu]
                assert row['local_ordinal']-begin[lane+'_ordinal'] == cpus[cpu]
                cpus[cpu] += 1
                if last_owner is not None and cpu != last_owner:
                    changes += 1
                last_owner = cpu
                raw = bytes.fromhex(row['state_le'])
                if cpu == 1:
                    kind, offset = raw[31],int.from_bytes(raw[32:36],'little')
                    if kind in [1,2] or (kind==4 and offset<len(program)):
                        image = sm1 if kind==2 else program
                        index = offset-0x10000 if kind==1 and offset>=0x10000 else offset
                        assert image[index]==op
                        media_hits[1]+=1
                else:
                    for start,data,byteorder in regions:
                        offset = pc-start
                        if 0 <= offset <= len(data)-2:
                            assert int.from_bytes(data[offset:offset+2],byteorder)==op
                            media_hits[0]+=1
                            break
                emit([cpu,pc,op,row['state_le'],tick-begin['ordinal'],row['cpu_tick']-begin[lane+'_tick']])
    assert len(markers)==2 and sum(cpus)==proof['instruction_records']
    start,end=markers[0][1],markers[-1][1]
    assert all(cpus[i]==end[lane+'_ordinal']-start[lane+'_ordinal'] for i,lane in enumerate(['m68k','z80']))
    assert sum(operations.values())==end['latch_count']-start['latch_count']
    if args.external_hold:
        assert cpus[0]>0 and cpus[1]==0 and start['external_reset'] and end['external_reset']
    else:
        assert min(cpus)>0 and changes>0 and media_hits==cpus
    return dict(count=sum(cpus),cpu_counts=cpus,matched_opcodes=media_hits,owner_changes=changes,
                latch_operations={'-'.join(map(str,k)):v for k,v in operations.items()},
                fences=markers,kind_counts=cpus,hash=digest.hexdigest())


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system',choices=BIOS,required=True)
    for name in ('content','bios','output'):
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--binary',type=Path)
    parser.add_argument('--bin',type=Path,default=ROOT/'target/release')
    parser.add_argument('--hash-dir',type=Path)
    parser.add_argument('--data-track',type=Path)
    parser.add_argument('--shared-save',type=Path,help='Load the same native MAME state before each independent launch interval')
    parser.add_argument('--shared-save-sha256')
    parser.add_argument('--external-hold',action='store_true')
    parser.add_argument('--start-frame',type=int,required=True)
    args=parser.parse_args()
    if bool(args.shared_save)!=bool(args.shared_save_sha256):
        parser.error('--shared-save and --shared-save-sha256 must be supplied together')
    for key,value in vars(args).items():
        if isinstance(value,Path):setattr(args,key,value.resolve())
    if args.system=='neogeo_cd':
        program=disc_program(args.data_track,'Z80.Z80')
    else:
        with zipfile.ZipFile(args.content) as cart:program=cart.read('093-m1.m1')
    sm1=None
    if args.system=='neogeo_mvs':
        with zipfile.ZipFile(args.bios) as bios:sm1=bios.read('sm1.sm1')
    regions=[(start,data,'little') for start,data,_ in reference_regions(args)]
    if args.system=='neogeo_cd' and not args.external_hold:
        # The title IPL explicitly places the 68000 file, already in guest byte order.
        entries=disc_program(args.data_track,'IPL.TXT').decode('ascii').splitlines()
        assert 'MAIN_PRG.PRG,0,000000' in entries
        regions.append((0,disc_program(args.data_track,'MAIN_PRG.PRG'),'big'))
    media=(program,regions,sm1)
    args.output.mkdir(parents=True)
    for name,windows in [('split',[1,1]),('whole',[2])]:
        run(args,media,args.output/name,windows,CLASSES,inspect)
    subprocess.run([args.bin/'emucap','compare-instruction-campaigns',args.output/'split/campaign.jsonl',args.output/'whole/campaign.jsonl'],check=True)


if __name__=='__main__':
    main()
