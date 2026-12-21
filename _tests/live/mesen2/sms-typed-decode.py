#!/usr/bin/env python3
"""Verify Game Gear and SMS Z80 program-byte provenance on banked ROM and executable RAM."""
import argparse
import importlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from sms_program_forgery import check as challenge

BLOCK='sms_program_read_block'
FENCE='sms_program_read_fence'


def run(args):
    out=args.output.resolve()
    out.mkdir(parents=True,exist_ok=False)
    bins=args.bin.resolve()
    media=args.media.resolve() if args.media else out/('banks.'+args.model)
    model=media.suffix.lower()[1:]
    if not args.media:
        mapper='sega' if model=='gg' else 'codemasters'
        importlib.import_module('sms-cartridge-fetch').guest(media,mapper,True,False)
        image=bytearray(media.read_bytes())
        for bank in [2,3]:
            base=512+bank*0x4000+0x2000+2
            extra=bytes.fromhex('dd 21 10 c0 dd cb 01 46 cb 40 ed 44 ed 44 c9')
            image[base:base+len(extra)]=extra
        media.write_bytes(image)
    env=dict(os.environ,EMUCAP_REPO_ROOT=str(args.repo.resolve()),EMUCAP_EMU_HOME=str(out/'home'),EMUCAP_PORT=str(free_port()))
    env.pop('MESEN_BIN',None)
    if args.native:env['MESEN_BIN']=str(args.native.resolve())
    w=Witness(out,env,bins/'emucap-mcp')
    launch=None
    try:
        w.process.initialize()
        launch=w.launch_frozen('gamegear',media,execution_profile='repeatable')
        cap=w.call('status')
        def record(origin,cls,fence):
            ref=w.call('debug',dict(operation='record_window',known_capability_revision=cap['capability_revision'],arguments=dict(
                origin=origin,frames=1,output_root=str(out),event_classes=['frame_boundary',cls,fence,'frame_completed'])))
            assert ref['integrity']=='complete',ref
            return ref
        record('launch_first_instruction','sms_z80_dispatch','mesen_instruction_counter_fence')
        if args.advance_frames:
            assert args.media and args.advance_frames > 0
            for _ in range(args.advance_frames):
                record('next_frame_boundary',BLOCK,FENCE)
        ref=record('next_frame_boundary',BLOCK,FENCE)
        root=Path(ref['bundle_path'])
        manifest=json.loads((root/'manifest.json').read_bytes())
        rows=[]
        for path in sorted((root/'events').glob('*.ndjson')):
            for e in map(json.loads,path.open()):
                if e['class']==BLOCK:rows.extend(struct.iter_unpack('<QQQQIHBB',bytes.fromhex(e['payload']['data'])))
        owners={}
        for seq,tick,master,ordinal,offset,pc,value,flags in rows:
            if not flags & 8:owners[ordinal]=[]
            if ordinal in owners:owners[ordinal].append((seq,tick,master,offset,pc,value,flags))
        starts={};ram_start=None
        stock={}
        for ordinal,reads in owners.items():
            _,_,_,offset,pc,value,kind=reads[0]
            if kind==1:starts.setdefault(offset,ordinal)
            if kind==3 and pc==0xa000:ram_start=ordinal
            if args.media and all((r[-1]&7)==1 for r in reads) and len(reads)<=4:
                stock.setdefault(len(reads),ordinal)
        def command(ordinal):
            return [bins/'emucap','verify-sms-cartridge-decode',root,'--manifest-sha256',ref['manifest_sha256'],'--rom',media,'--ordinal',str(ordinal)]
        def check(ordinal):
            checked=json.loads(subprocess.check_output(command(ordinal)))
            r=checked['selected']
            assert r['ordinal']==ordinal
            src=media.read_bytes()
            assert bytes(src[i] for i in r['file_offsets']).hex()==r['encoding']
            assert r['program_reads'][0]['tick']==owners[ordinal][0][1]
            assert r['program_reads'][-1]['master_clock']==owners[ordinal][-1][2]
            return dict(encoding=r['encoding'],pc=r['pc'],ordinal=ordinal,file_offsets=r['file_offsets'],control=r['control'],
                        successor=checked['observed_successor']['pc'] if checked['observed_successor'] else None)
        proofs=[]
        if args.media:
            for ordinal in stock.values():proofs.append(check(ordinal))
            assert any(len(p['file_offsets'])>1 for p in proofs)
        else:
            for bank in [2,3]:
                base=bank*0x4000+0x2000
                for delta,encoding in [(0,'3e'+hex(0x40+bank)[2:]),(2,'dd2110c0'),(6,'ddcb0146'),(10,'cb40'),(12,'ed44')]:
                    p=check(starts[base+delta])
                    assert p['encoding']==encoding and p['successor']==0xa000+delta+len(bytes.fromhex(encoding)),p
                    assert p['file_offsets'][0]==512+base+delta
                    proofs.append(p)
            call=next(o for o,rs in owners.items() if [r[5] for r in rs]==[0xcd,0,0xa0] and o+1 in owners)
            link=check(call)
            assert link['control']=={'action':'linked_transfer','target':{'direct_pc':0xa000},'return_site':link['pc']+3}
            assert link['successor']==0xa000
            proofs.append(link)
            ret=next(o for o in range(call+1,call+16) if o in owners and owners[o][0][5]==0xc9)
            returned=check(ret)
            assert returned['control']=={'action':'return','indirect':'Stack'} and returned['successor']==link['pc']+3
            proofs.append(returned)
            ram=w.call('read_memory',dict(memory_type='smsMemory',address=0xc010,length=4))['hex'].lower()
            assert ram=='424342ab',ram
            assert ram_start is not None
            bad=subprocess.run(command(ram_start),capture_output=True)
            assert bad.returncode and b'non-cartridge backing' in bad.stderr,bad.stderr
        summary=dict(runtime={k:manifest['runtime'].get(k) for k in ['server_build','adapter_build','runtime_components_sha256','content']},
                     manifest_sha256=ref['manifest_sha256'],model=model,program_reads=len(rows),primary_opcodes=len(owners),proofs=proofs)
        if not args.media:
            summary.update(guest_ram=ram,cartridge_ram_rejected=True,rejections=challenge(bins/'emucap',root,media,starts[0xa000]))
        (out/'result.json').write_text(json.dumps(summary,indent=2)+'\n')
    finally:
        try:
            if launch:w.call('stop',dict(launch_id=launch['launch_id']))
        finally:w.process.close()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--media',type=Path)
    p.add_argument('--advance-frames',type=int,default=0)
    p.add_argument('--model',choices=['gg','sms'],default='gg')
    p.add_argument('--bin',type=Path,default=ROOT/'target/release')
    p.add_argument('--repo',type=Path,default=ROOT)
    p.add_argument('--native',type=Path)
    run(p.parse_args())
