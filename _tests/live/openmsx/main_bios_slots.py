#!/usr/bin/env python3
"""Distinguish two identical RET fetches at the same PC in BIOS and cartridge."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from processor_clock import ROOT, Witness, free_port
from z80_recording import FENCE, PROFILES
from saved_coordinate import check_saved_coordinate, check_verified_restore

BIOS = 'msx_z80_main_bios_instruction'
CART = 'msx_z80_cartridge_instruction'


def make_cartridge(path, image):
    # Pick an existing RET byte in page 1 of the operator-provided firmware.
    target = image.index(0xc9, 0x4100, 0x8000)
    call = bytes([0xcd]) + target.to_bytes(2, 'little')
    # Run from page 3 while page 1 alternates between BIOS and cartridge.
    stub = (bytes.fromhex('db a8 32 80 d1 e6 f3 d3 a8') + call
            + bytes.fromhex('3a 80 d1 d3 a8') + call + bytes.fromhex('c3 00 d0'))
    rom = bytearray(16384)
    rom[:4] = b'AB\x10\x40'
    init = bytes.fromhex('f3 21 00 42 11 00 d0 01') + len(stub).to_bytes(2, 'little')
    init += bytes.fromhex('ed b0 c3 00 d0')
    rom[16:16+len(init)] = init
    assert not (0x4200 <= target < 0x4200 + len(stub))
    rom[0x200:0x200+len(stub)] = stub
    rom[target-0x4000] = 0xc9
    path.write_bytes(rom)
    return target


def verify(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(out/'home'),
               EMUCAP_PORT=str(free_port()))
    if args.firmware:
        env['EMUCAP_OPENMSX_FIRMWARE'] = str(args.firmware.resolve())
    bios = args.bios.resolve()
    cart = out/'bios-slots.rom'
    target = make_cartridge(cart, bios.read_bytes())
    bins = args.bin_dir.resolve()
    w = Witness(out, env, bins/'emucap-mcp')
    launch = None
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch', dict(system=args.system, content_path=str(cart), display=False, sound=False))
        status = w.call('status')
        if status['state'] != 'frozen':
            w.call('pause')
        bp = w.call('set_breakpoint', dict(kind='exec', memory_type='memory', start=0xd000,
                                           end=0xd000, pause_on_hit=True))
        assert w.call('step', dict(unit='frames', count=500))['reason'] == 'breakpoint'
        hit, = w.call('poll_events')['events']
        assert hit['pc'] == 0xd000
        w.call('clear_breakpoint', dict(id=bp['id']))
        save = str(out/'slot-loop.state')
        parked = w.call('get_state')
        assert parked['state']['PC'] == 0xd000
        saved = w.call('save_state', dict(path=save))
        observation = saved['serialization_observation']
        assert observation['before'] == observation['after']
        clock = parked['processor_observation']['clock']
        assert observation['before']['processor_observation']['clock'] == clock
        assert observation['before']['state'] == parked['state']
        check_saved_coordinate(Path(save), observation)
        check_verified_restore(w, Path(save), observation)
        (out/'bundles').mkdir()
        results = {}
        for cls, operation, image, flag in [(BIOS, 'lookup-msx-main-bios-fetch', bios, '--bios'),
                                              (CART, 'lookup-msx-cart-fetch', cart, '--rom')]:
            w.call('load_state', dict(path=save))
            restored = w.call('get_state')
            assert restored['state'] == parked['state']
            assert restored['processor_observation']['clock'] == clock
            assert restored['processor_observation']['clock_epoch'] != parked['processor_observation']['clock_epoch']
            w.call('step', dict(unit='frames', count=1))
            ref = w.call('debug', dict(operation='record_window',
                known_capability_revision=status['capability_revision'], arguments=dict(
                frames=1, origin='next_frame_boundary', event_classes=['frame_boundary', cls, FENCE,
                'frame_completed'], output_root=str(out/'bundles'))))
            assert ref['integrity'] == 'complete', ref
            bundle = Path(ref['bundle_path'])
            receipt = json.loads(subprocess.check_output([bins/'emucap', operation, bundle,
                '--manifest-sha256', ref['manifest_sha256'], flag, image, '--address', hex(target)]))
            counts = [0,0]
            digest = hashlib.sha256()
            for segment in sorted((bundle/'events').glob('*.ndjson')):
                with segment.open() as rows:
                    for e in map(json.loads,rows):
                        if e['class'] != cls:
                            continue
                        p = dict(e['payload'])
                        kind, offset = p.pop('source_kind'), p.pop('rom_offset')
                        del p['mapper'], p['epoch'], p['ordinal']
                        if p['pc'] == target:
                            in_cart = p['primary_slot']
                            assert in_cart in (0,1) and p['secondary_slot'] == 0 and p['opcode'] == 0xc9
                            owned = in_cart == int(cls == CART)
                            assert kind == int(owned)
                            assert offset == (target - 0x4000 * in_cart if owned else 0)
                            counts[in_cart] += 1
                        digest.update(json.dumps([e['clock']['tick'], p],sort_keys=True).encode() + b'\n')
            assert min(counts) > 1, counts
            if cls == BIOS:
                assert receipt['occurrences'] == counts[0] and receipt['file_offset'] == target
            else:
                loc, = receipt['locations']
                assert loc['occurrences'] == counts[1] and loc['file_offset'] == target-0x4000
            results[cls] = dict(dispatch_sha256=digest.hexdigest(), slot_fetches=counts, receipt=receipt)
        assert results[CART]['dispatch_sha256'] == results[BIOS]['dispatch_sha256']
        # Replace the generated RAM loop to sample the interrupt-enable delay after EI.
        w.call('load_state', dict(path=save))
        w.call('write_memory', dict(memory_type='memory', address=0xd000, hex='fb00f3'))
        iff_samples = []
        for index, expected in enumerate((3, 7, 0)):
            w.call('step', dict(unit='instructions', count=1))
            probe = out/f'iff-{index}.state'
            observed = w.call('save_state',dict(path=str(probe)))['serialization_observation']
            regs = check_saved_coordinate(probe, observed)
            assert (regs['PC'], regs['IFF']) == (0xd001 + index, expected), regs
            iff_samples.append(regs['IFF'])
        (out/'result.json').write_text(json.dumps(dict(system=args.system, server=status['server_build'],
            target=target, serialization=observation, saved_iff=iff_samples, views=results), indent=2)+'\n')
    finally:
        try:
            if launch and launch.get('launch_id'):
                w.call('stop',dict(launch_id=launch['launch_id']))
        finally:
            w.process.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system', choices=PROFILES, required=True)
    parser.add_argument('--bios', type=Path, required=True)
    parser.add_argument('--firmware', type=Path)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--bin-dir', type=Path, default=ROOT/'target/release')
    verify(parser.parse_args())
