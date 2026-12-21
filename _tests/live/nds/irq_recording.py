#!/usr/bin/env python3
"""Verify independently counted IRQ acceptances and SPSR restorations in joint CPU frames."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import shutil
import subprocess
from dispatch_recording import generated_rom
from processor_clock import ROOT, Witness, free_port

CPU = 'nds_scheduler_instruction'
IRQ = 'nds_irq_transition'
FENCE = IRQ+'_fence'
CLASSES = ['frame_boundary',CPU,CPU+'_fence',IRQ,FENCE,'frame_completed']


def reject_rehashed(cli,out,ref):
    for label,cls,field,reason in (
        ('counter',FENCE,'native_count','IRQ fence count'),
        ('wrong-owner',IRQ,'global_ordinal','invalid accepted IRQ'),
        ('wrong-vector',IRQ,'opcode','IRQ vector instruction'),
        ('wrong-sequence',IRQ,'sequence','native IRQ sequence gap'),
        ('wrong-return',IRQ,'cpu_tick','IRQ return differs'),
    ):
        bundle=out/label/Path(ref['bundle_path']).name
        shutil.copytree(ref['bundle_path'],bundle)
        manifest=json.loads((bundle/'manifest.json').read_text())
        member=next(v for v in manifest['members'] if v['role']=='events')
        segment=bundle/member['path']
        rows=[json.loads(l) for l in segment.read_bytes().splitlines()]
        match=next(e['payload'] for e in rows if e['class']==cls and
                   (cls!=FENCE or e['payload']['closing']) and
                   (cls!=IRQ or e['payload']['kind']==int(label=='wrong-return')))
        match[field]^=1
        data=b''.join(json.dumps(r,separators=(',',':')).encode()+b'\n' for r in rows)
        segment.write_bytes(data);member.update(bytes=len(data),sha256=hashlib.sha256(data).hexdigest())
        raw=json.dumps(manifest,separators=(',',':')).encode();(bundle/'manifest.json').write_bytes(raw)
        p=subprocess.run([cli,'verify-instruction-trace',bundle,'--manifest-sha256',hashlib.sha256(raw).hexdigest(),'--require-nds-irq'],capture_output=True,text=True)
        assert p.returncode and reason in p.stderr,(label,p.stderr)

def run(args,masked,cold=False):
    out=args.output.resolve()/('enabled-cold' if cold else 'masked' if masked else 'enabled')
    out.mkdir(parents=True,exist_ok=False)
    rom=out/'irq.nds'
    generated_rom(rom)
    image=bytearray(rom.read_bytes())
    for base in (0x400,0x800):
        if masked:
            assert struct.unpack_from('<I',image,base+40)[0]==0xe5845208
            struct.pack_into('<I',image,base+40,0xe1a00000)
            # Both cores sample IE, IF and IME using architectural 32-bit MMIO.
            # The debugger's byte-wise GDB memory reads do not expose IE reliably.
            struct.pack_into('<4I',image,base+16*4,0xe3a04301,0xe5946210,0xe5947214,0xe5948208)
        # Execute SUBS PC,LR,#4 in FIQ with an initialized SPSR. This is the same
        # encoding as the real BIOS IRQ return, with a different banked source mode.
        for i,word in enumerate((0xe361f01f,0xe28fe008,0xe25ef004,0xe1a00000),12):
            struct.pack_into('<I',image,base+i*4,word)
    rom.write_bytes(image)
    env=dict(os.environ,EMUCAP_PORT=str(free_port()),EMUCAP_EMU_HOME=str(out/'home'),EMUCAP_REPO_ROOT=str(ROOT))
    if args.binary:env['EMUCAP_DESMUME_BIN']=str(args.binary.resolve())
    bin_dir=args.bin_dir.resolve()
    w=Witness(out,env,bin_dir/'emucap-mcp')
    cli=bin_dir/'emucap';launch=None
    try:
        w.process.initialize();w.call('bootstrap')
        launch=w.call('launch',dict(system='nds',content_path=str(rom),display=False,sound=False))
        status=w.call('status')
        if status['state']!='frozen':w.call('pause')
        rev=status['capability_revision']
        assert {IRQ,FENCE} <= {c['id'] for c in status['recording_capability']['event_classes']}
        def debug(method, params, error=False):
            return w.call('debug',dict(operation=method,arguments=params,known_capability_revision=rev),error=error)
        def step():w.call('step',dict(unit='frames',count=1))
        def capture(n,classes=CLASSES,error=False):
            return debug('record_window',dict(origin='next_frame_boundary',frames=n,event_classes=classes,
                    output_root=str(out/'bundles')),error)
        def rows(ref):
            directory=Path(ref['bundle_path'])
            return [json.loads(l) for p in sorted((directory/'events').glob('*.ndjson')) for l in p.read_bytes().splitlines()]
        def verify(ref):
            assert ref['integrity']=='complete',ref
            return json.loads(subprocess.check_output([cli,'verify-instruction-trace',ref['bundle_path'],
                       '--manifest-sha256',ref['manifest_sha256'],'--require-nds-irq']))['nds_irq']
        (out/'bundles').mkdir()
        capture(1,[*CLASSES,'nds_key_read_with_cpu','nds_key_read_fence'],True)
        capture(1,[c for c in CLASSES if c!=FENCE],True)
        state=out/'before.state'
        step();w.call('save_state',dict(path=str(state)))
        def trial(parts):
            step()
            cursor=debug('read_irq_transitions',{})['next_cursor']
            refs=[capture(n) for n in parts];receipts=[verify(r) for r in refs]
            flat=[e for r in refs for e in rows(r)]
            transitions=[e['payload'] for e in flat if e['class']==IRQ]
            actual=[]
            while True:
                page=debug('read_irq_transitions',dict(cursor=cursor))
                actual.extend(page['entries']);cursor=page['next_cursor']
                if cursor['next_sequence']==page['end_sequence']:break
            assert [e['sequence'] for e in transitions]==[e['sequence'] for e in actual],(transitions,actual)
            for t,h in zip(transitions,actual):
                assert t['kind']==int(h['kind']=='irq_return') and t['cpu_id']==int(h['cpu']=='arm7')
                assert t['global_ordinal']==h.get('next_global_ordinal',h.get('global_ordinal'))
                assert t['local_ordinal']==h.get('next_cpu_ordinal',h.get('cpu_ordinal'))
                assert t['cpu_tick']==h['clock']['tick'] and t['opcode']==h.get('opcode',h.get('vector_opcode'))
                assert all(t[k]==h[k] for k in ('pc','destination_pc','cpsr_before','cpsr_after','spsr_irq','lr_irq'))
            assert len(transitions)==receipts[-1]['end_sequence']-receipts[0]['first_sequence']
            fake=[e for e in flat if e['class']==CPU and e['payload']['opcode']==0xe25ef004 and e['payload']['cpsr']&31==17]
            assert fake, 'negative control instruction never executed'
            assert not {e['payload']['ordinal'] for e in fake}.intersection(t['global_ordinal'] for t in transitions if t['kind']==1)
            if masked:
                assert not transitions
                for cpu in range(2):
                    # The CPU row following the loads contains the values actually returned.
                    boundary=(0x02000000,0x03800000)[cpu]+20*4
                    samples=[e['payload'] for e in flat if e['class']==CPU and
                             e['payload']['cpu_id']==cpu and e['payload']['pc']==boundary]
                    assert any(p['r8']==0 and p['r6'] & p['r7'] & 1 for p in samples), (cpu,boundary,len(samples))
            else:
                assert {(t['cpu_id'],t['kind']) for t in transitions}=={(0,0),(0,1),(1,0),(1,1)}
            guest=[{k:v for k,v in t.items() if k not in ('sequence','epoch','global_ordinal','local_ordinal')} for t in transitions]
            index=out/('campaign-'+str(len(parts))+'.jsonl')
            manifest=json.loads((Path(refs[0]['bundle_path'])/'manifest.json').read_text())
            start=manifest['scope']['f_start']
            index.write_text(''.join(json.dumps(row)+'\n' for row in [
                dict(origin='next_frame_boundary',f_start=start,f_end=start+sum(parts)),
                *[{k:r[k] for k in ('bundle_path','manifest_sha256')} for r in refs]]))
            campaign=json.loads(subprocess.check_output([cli,'verify-instruction-campaign',index]))['nds_irq']
            assert campaign['first_sequence']==receipts[0]['first_sequence'] and campaign['end_sequence']==receipts[-1]['end_sequence']
            return dict(receipts=receipts,refs=refs,campaign=campaign,fake_returns=len(fake),guest=guest,epoch=cursor['clock_epoch'])
        if cold:
            result=trial([2])
            comparison=json.loads(subprocess.check_output([cli,'compare-instruction-campaigns',
                out.parent/'enabled/campaign-2.jsonl',out/'campaign-1.jsonl']))
            (out/'result.json').write_text(json.dumps(dict(whole=result,comparison=comparison),indent=2)+'\n')
            return
        split=trial([1,1])
        w.call('load_state',dict(path=str(state)));whole=trial([2])
        assert split['epoch']!=whole['epoch'] and split['guest']==whole['guest']
        if not masked:reject_rehashed(cli,out,whole['refs'][0])
        (out/'result.json').write_text(json.dumps(dict(split=split,whole=whole,native=launch.get('host_build')),indent=2)+'\n')
    finally:
        try:
            if launch:w.call('stop',dict(launch_id=launch['launch_id']))
        finally:w.process.close()

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--bin-dir',type=Path,default=ROOT/'target/release')
    parser.add_argument('--binary',type=Path)
    args=parser.parse_args()
    for masked in (False,True):run(args,masked)
    run(args,False,cold=True)
