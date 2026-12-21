#!/usr/bin/env python3
"""Run a guest timer IRQ storm and compare archive retention with the 1,024-transition live history."""
import argparse
import json
import os
import struct
import subprocess
from pathlib import Path
from irq_recording import CLASSES
from processor_clock import ROOT,Witness,cartridge,free_port

def body(cpu):
    # Install a BIOS callback that clears timer 0 IF. Run the timer at reload fffe,
    # with IE.3 and IME enabled; no host writes manufacture any IRQ records.
    words=[0xe321f01f,0xe59f4034,0xe28f5020,0xe5845000,
        0xe3a04301,0xe3a05008,0xe5845210,0xe3a05001,0xe5845208,
        0xe59f5018,0xe5845100,0xeafffffe,
        0xe3a04301,0xe3a05008,0xe5845214,0xe12fff1e,
        (0x00803ffc,0x03fffffc)[cpu],0x00c0fffe]
    return struct.pack('<'+'I'*len(words),*words)

def run(args):
    out=args.output.resolve();out.mkdir(parents=True,exist_ok=False)
    rom=out/'timer.nds';cartridge(rom,[body(0),body(1)])
    env=dict(os.environ,EMUCAP_PORT=str(free_port()),EMUCAP_EMU_HOME=str(out/'home'),EMUCAP_REPO_ROOT=str(ROOT))
    if args.binary:env['EMUCAP_DESMUME_BIN']=str(args.binary.resolve())
    binaries=args.bin_dir.resolve();w=Witness(out,env,binaries/'emucap-mcp');launch=None
    try:
        w.process.initialize();w.call('bootstrap')
        launch=w.call('launch',dict(system='nds',content_path=str(rom),display=False,sound=False))
        status=w.call('status')
        if status['state']!='frozen':w.call('pause')
        def debug(op,args):
            return w.call('debug',dict(operation=op,arguments=args,known_capability_revision=status['capability_revision']))
        w.call('step',dict(unit='frames',count=1))
        def capture(limits):
            cursor=debug('read_irq_transitions',dict(limit=1))
            ref=debug('record_window',dict(origin='next_frame_boundary',frames=1,event_classes=CLASSES,
                output_root=str(out),limits=dict(max_host_ms=120000,**limits)))
            end=debug('read_irq_transitions',dict(limit=1))
            first,stop=cursor['end_sequence'],end['end_sequence']
            assert end['first_retained']>first and end['first_retained']==stop-1024,(cursor,end)
            proc=subprocess.run([binaries/'emucap','verify-instruction-trace',ref['bundle_path'],
                '--manifest-sha256',ref['manifest_sha256'],'--require-nds-irq'],capture_output=True,text=True)
            if args.legacy_ring or limits:
                assert ref['integrity']!='complete' and ref['execution_outcome']=='loss_detected' and ref['dropped']>=stop-first,ref
                assert proc.returncode
                receipt=None
            else:
                assert ref['integrity']=='complete' and ref['dropped']==0,ref
                assert proc.returncode==0,proc.stderr
                receipt=json.loads(proc.stdout)['nds_irq']
                assert [receipt['first_sequence'],receipt['end_sequence']]==[first,stop],receipt
                assert sum(receipt['accepted']+receipt['returned'])==stop-first,receipt
                assert min(receipt['accepted']+receipt['returned'])>0,receipt
            return dict(first=first,end=stop,retained=end['first_retained'],ref=ref,irq=receipt)
        # Recover on the next VBlank after forcing the producer's actual IRQ bound.
        result={}
        if not args.legacy_ring:
            result['small_limit']=capture(dict(max_events=512))
        result['storm']=capture({})
        (out/'result.json').write_text(json.dumps(result,indent=2)+'\n')
    finally:
        try:
            if launch:w.call('stop',dict(launch_id=launch['launch_id']))
        finally:w.process.close()
if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--bin-dir',type=Path,default=ROOT/'target/release');parser.add_argument('--binary',type=Path)
    parser.add_argument('--legacy-ring',action='store_true',help='expect 0029/0030 ring overwrite failure')
    run(parser.parse_args())
