#!/usr/bin/env python3
"""Check serviced Z80 operands against a bank-switched guest and independently read RAM."""
import argparse
import json
import os
from pathlib import Path
import subprocess

from cartridge_fetch import LOOP, TARGET, make_cart
from processor_clock import ROOT, Witness, free_port
from z80_recording import FENCE, PROFILES
from z80_decode_reseal import reject

CLASS = 'msx_z80_program_instruction'


def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    rom = args.media.resolve() if args.media else output / 'banks.rom'
    if not args.media:
        make_cart(rom)
    image = bytearray(rom.read_bytes())
    # BIT 0,(IX+1) uses an actual data access separate from the four program bytes.
    suffix = bytes.fromhex('dd 21 a0 d1 dd cb 01 46 cb 40 ed 44 ed 44 c9')
    for base in ([] if args.media else [0x2120, 0x8120]):
        image[base + 2:base + 2 + len(suffix)] = suffix
    if not args.media:
        rom.write_bytes(image)
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(output/'home'),
               EMUCAP_REPO_ROOT=str(ROOT))
    if args.firmware:
        env['EMUCAP_OPENMSX_FIRMWARE'] = str(args.firmware.resolve())
    binaries = args.bin.resolve()
    w = Witness(output, env, binaries/'emucap-mcp')
    launch = None
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch', dict(system=args.system, content_path=str(rom), display=False, sound=False))
        status = w.call('status')
        assert CLASS in {c['id'] for c in status['recording_capability']['event_classes']}
        if args.start_field is not None:
            assert args.media and args.start_field > 0
            w.call('step',dict(unit='frames',count=args.start_field))
        else:
            entry = int.from_bytes(image[2:4], 'little') if args.media else LOOP
            bp = w.call('set_breakpoint',dict(kind='exec', memory_type='memory', start=entry, end=entry, pause_on_hit=True))
            for _ in range(8):
                if w.call('step', dict(unit='frames',count=500)).get('reason') == 'breakpoint':
                    break
            hit, = w.call('poll_events')['events']
            assert hit['pc'] == entry
            w.call('clear_breakpoint',dict(id=bp['id']))
            w.call('step',dict(unit='frames', count=args.settle_frames))
        if not args.media:
            ram=w.call('read_memory',dict(memory_type='memory',address=0xd1a0,length=2))['hex'].lower()
            assert ram == '3572', ram
        base=output/'bundles'
        base.mkdir()
        ref=w.call('debug',dict(operation='record_window',known_capability_revision=status['capability_revision'],
             arguments=dict(frames=1,origin='next_frame_boundary',output_root=str(base),
                            event_classes=['frame_boundary',CLASS,FENCE,'frame_completed'])))
        runtime=json.loads((Path(ref['bundle_path'])/'manifest.json').read_text())['runtime']
        builds={key:runtime[key] for key in ('server_build','adapter_build','emulator_build','emulator_patchset_sha256')}
        selected={}
        stock={}
        rows=0
        for segment in sorted((Path(ref['bundle_path'])/'events').glob('*.ndjson')):
            with segment.open() as f:
                for event in map(json.loads,f):
                    if event['class'] == CLASS:
                        row=event['payload']
                        rows += 1
                        if row['source_kind'] == 1:
                            selected.setdefault(row['rom_offset'],row['ordinal'])
                            if args.media:
                                reads=bytes.fromhex(row['program_reads'])
                                if all(r==1 for r in reads[4::8]):
                                    stock.setdefault(reads[0],row['ordinal'])
        if args.media:
            checks=[]
            for suffix,ordinal in sorted(stock.items()):
                cmd=[binaries/'emucap','verify-msx-cartridge-decode',ref['bundle_path'],'--manifest-sha256',
                     ref['manifest_sha256'],'--rom',rom,'--ordinal',str(ordinal)]
                checked=json.loads(subprocess.check_output(cmd))
                selected_row=checked['selected']
                assert checked['instruction_records']==rows and len(selected_row['file_offsets'])==suffix+1
                assert bytes(image[i] for i in selected_row['file_offsets']).hex()==selected_row['encoding']
                checks.append(selected_row)
            assert any(len(c['file_offsets'])>1 for c in checks)
            report=dict(system=args.system,hardware=PROFILES[args.system],runtime=builds,host=launch['host_build'],manifest_sha256=ref['manifest_sha256'],
                        instruction_records=rows,checks=checks)
            (output/'result.json').write_text(json.dumps(report,indent=2)+'\n')
            return
        def verify(offset, expected, next_pc):
            cmd=[binaries/'emucap','verify-msx-cartridge-decode',ref['bundle_path'],'--manifest-sha256',
                 ref['manifest_sha256'],'--rom',rom,'--ordinal',str(selected[offset])]
            result=json.loads(subprocess.check_output(cmd))
            r=result['selected']
            assert r['encoding']==expected.hex() and r['file_offsets']==list(range(offset,offset+len(expected))),r
            assert result['observed_next_pc']==next_pc,result
            return r
        checks=[]
        for bank,value in [(1,0x35),(4,0x72)]:
            off=bank*8192+0x120
            for delta,n,pc in [(0,2,TARGET+2),(2,4,TARGET+6),(6,4,TARGET+10),(10,2,TARGET+12),(12,2,TARGET+14)]:
                checks.append(verify(off+delta,bytes(image[off+delta:off+delta+n]),pc))
        call=verify(0x16,bytes.fromhex('cd2061'),TARGET)
        assert call['control']=={'action':'linked_transfer','target':{'direct_pc':TARGET},'return_site':0x4019}
        changed=output/'wrong.rom'
        image[-1]^=1
        changed.write_bytes(image)
        negative=subprocess.run([binaries/'emucap','verify-msx-cartridge-decode',ref['bundle_path'],
             '--manifest-sha256',ref['manifest_sha256'],'--rom',changed,'--ordinal',str(selected[0x2120])],capture_output=True)
        assert negative.returncode and b'raw MSX cartridge differs' in negative.stderr
        rejections=reject(binaries/'emucap',ref,rom,selected[0x2120])
        report=dict(system=args.system,hardware=PROFILES[args.system],runtime=builds,host=launch['host_build'],manifest_sha256=ref['manifest_sha256'],
                    rejections=rejections,instruction_records=rows,observed_ram=ram,checks=checks+[call],wrong_rom_rejected=True)
        (output/'result.json').write_text(json.dumps(report,indent=2)+'\n')
    finally:
        try:
            if launch:
                w.call('stop',dict(launch_id=launch['launch_id']))
        finally:
            w.process.close()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--system',choices=PROFILES,required=True)
    p.add_argument('--media',type=Path)
    p.add_argument('--start-field', type=int, help='capture the field at this cold-launch VDP position')
    p.add_argument('--settle-frames', type=int, default=2)
    p.add_argument('--firmware',type=Path)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--bin',type=Path,default=ROOT/'target/release')
    run(p.parse_args())
