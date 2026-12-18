#!/usr/bin/env python3
"""Record a maintained Mesen main-CPU launch and verify its independently fenced dispatch trace."""
import argparse
import hashlib
import json
import os
import runpy
import struct
from pathlib import Path
import socket
import subprocess

from support import ROOT, McpProcess, staged_core

SYSTEM = {'.gb': 'gb', '.gbc': 'gbc', '.nes': 'nes', '.gba': 'gba', '.sms': 'gamegear', '.gg': 'gamegear'}
CLASSES = ['frame_boundary', 'mesen_instruction_fence', 'mesen_cpu_dispatch', 'frame_completed']
REGISTER_CLASSES = {'nes': 'nes_rp2a03_dispatch', 'gb': 'gb_sm83_dispatch',
                    'gbc': 'gb_sm83_dispatch', 'gamegear': 'sms_z80_dispatch',
                    'gba': 'gba_arm7tdmi_dispatch'}


def verify_arm7_registers(parked, dispatch):
    first = dispatch[0]['payload']
    assert first['pc'] == parked['cpu.pipeline.execute.address']
    assert first['opcode'] == parked['cpu.pipeline.execute.opCode']
    assert all(first[f'r{i}'] == parked[f'cpu.r{i}'] for i in range(16))
    # The full BIOS starts in ARM supervisor mode with IRQ and FIQ masked.
    assert first['pc'] == 0 and first['cpsr'] & 0xff == 0xd3
    masks = {'negative':31, 'zero':30, 'carry':29, 'overflow':28,
             'irqDisable':7, 'fiqDisable':6, 'thumb':5}
    for name, bit in masks.items():
        assert bool(first['cpsr'] & (1 << bit)) == parked['cpu.cpsr.' + name]
    modes = {0x10:'usr', 0x11:'fiq', 0x12:'irq', 0x13:'svc',
             0x17:'abt', 0x1b:'und', 0x1f:'usr'}
    for event in dispatch:
        row = event['payload']
        bank = modes[row['cpsr'] & 31]
        assert row['width'] == (2 if row['cpsr'] & 32 else 4)
        assert row['opcode'] < 1 << (8 * row['width'])
        assert row['r15'] == (row['pc'] + 2 * row['width']) & 0xffffffff
        assert row['spsr_valid'] == (bank != 'usr')
        assert row['spsr'] == (0 if bank == 'usr' else row['spsr_' + bank])
        for i in range(8, 15):
            suffix = bank if i >= 13 or bank == 'fiq' else 'usr'
            assert row[f'r{i}'] == row[f'r{i}_{suffix}']


def verify_registers(system, parked_cpu, dispatch):
    first = dispatch[0]["payload"]
    register_keys = set(first) - {'epoch', 'ordinal', 'opcode_prefix'}
    for key in register_keys:
        stem, *parts = key.split('_')
        native_key = stem + ''.join(part.capitalize() for part in parts)
        assert first[key] == parked_cpu['cpu.' + native_key], (key, first, parked_cpu)
    # Compare a later state transition to the instruction that caused it.
    loads = {'nes': {0xa9:'a', 0xa2:'x', 0xa0:'y'},
             'gb': {0x3e:'a',0x06:'b',0x0e:'c',0x16:'d',0x1e:'e',0x26:'h',0x2e:'l'},
             'gamegear': {0x3e:'a',0x06:'b',0x0e:'c',0x16:'d',0x1e:'e',0x26:'h',0x2e:'l'}}
    loads = loads['gb' if system == 'gbc' else system]
    # 8-bit INC/DEC arithmetic holds independently of boot ROM contents.
    deltas = ({0xe8:('x',1),0xc8:('y',1),0xca:('x',-1),0x88:('y',-1)}
              if system == 'nes' else
              {op + dec: (key, 1 if dec == 0 else -1)
               for op, key in zip((4,12,20,28,36,44,60), 'bcdehla') for dec in (0,1)})
    changed = 0
    for left, right in zip(dispatch, dispatch[1:]):
        a, b = left['payload'], right['payload']
        op = a['opcode_prefix']
        if op in deltas and b['pc'] == (a['pc']+1) & 0xffff:
            key, delta = deltas[op]
            assert b[key] == (a[key]+delta) & 255, (a,b)
            changed += 1
        elif op in loads and b['pc'] == (a['pc']+2) & 0xffff:
            changed += a[loads[op]] != b[loads[op]]
    assert changed, 'fixture did not exercise a register transition'


def run(rom, root, cli, server, registers, banked_fixture=False):
    root.mkdir(parents=True, exist_ok=False)
    firmware = None
    expected = []
    if banked_fixture:
        # LDR pc,[pc,#-4] at reset jumps directly into the generated Game Pak.
        firmware = root / 'jump-to-cart.bin'
        firmware.write_bytes(struct.pack('<II', 0xe51ff004, 0x08000000).ljust(16384, b'\x00'))
        rom = root / 'banked.gba'
        fixture = runpy.run_path(str(ROOT / '_tests/native/mesen-gba-dispatch-registers.py'))
        expected = fixture['cartridge'](rom)
    bundles = root / 'bundles'
    bundles.mkdir()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    system = SYSTEM[rom.suffix]
    dispatch_class = REGISTER_CLASSES[system] if registers else 'mesen_cpu_dispatch'
    classes = (['frame_boundary', 'mesen_instruction_counter_fence', dispatch_class, 'frame_completed']
               if registers else CLASSES)
    env = dict(os.environ, EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_PORT=str(port),
               EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='dispatch-'+rom.suffix[1:])
    if firmware:
        env['EMUCAP_GBA_BIOS'] = str(firmware)
    mcp = McpProcess(server, env, root/'mcp.log')
    launch = None
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        launch = mcp.tool('launch', dict(content_path=str(rom), system=system,
                          name='main-dispatch', start_frozen=True, display=False, sound=False))
        status = mcp.tool('status', {})
        (root/'status.json').write_text(json.dumps(status))
        assert set(classes) <= {e['id'] for e in status['recording_capability']['event_classes']}
        assert ('reset_release' in status['recording_capability']['origins']) == (system == 'nes')

        inventory = launch['host_build'].get('runtime_components')
        fingerprint = None
        if inventory:
            material = json.dumps(inventory, sort_keys=True, separators=(',', ':')).encode()
            fingerprint = hashlib.sha256(material).hexdigest()
            assert launch['host_build']['runtime_components_sha256'] == fingerprint
            assert status['host_build']['runtime_components_sha256'] == fingerprint
            generation = root / 'home' / 'sessions' / str(port) / 'generations' / launch['launch_id']
            core = staged_core(generation / 'emulators' / 'mesen2', inventory['native_core'])
            assert hashlib.sha256(core.read_bytes()).hexdigest() == inventory['native_core_sha256']
            assert hashlib.sha256(core.with_name('Mesen.dll').read_bytes()).hexdigest() == inventory['managed_assembly_sha256']
        parked_cpu = mcp.tool('get_state', {'groups': ['cpu']})['state'] if registers else {}

        def capture(origin, **extra):
            params = dict(origin=origin, frames=1, event_classes=classes, output_root=str(bundles), **extra)
            return mcp.tool('debug', dict(operation='record_window',
                            known_capability_revision=status['capability_revision'], arguments=params), timeout=240)

        def check(origin):
            run = capture(origin)
            bundle = Path(run['bundle_path'])
            manifest = json.loads((bundle/'manifest.json').read_bytes())
            assert manifest['runtime'].get('runtime_components_sha256') == fingerprint
            assert manifest['cleanup']['hooks'] == 'released', manifest['terminal']
            receipt = json.loads(subprocess.check_output([cli, 'verify-instruction-trace', bundle,
                                 '--manifest-sha256', run['manifest_sha256']]))
            events = [json.loads(line) for path in sorted((bundle/'events').glob('*.ndjson'))
                      for line in path.read_bytes().splitlines()]
            dispatch = [e for e in events if e['class'] == dispatch_class]
            coverage = receipt['producer_coverage']
            assert coverage['first_ordinal'] == 0 and len(dispatch) == coverage['end_ordinal_exclusive']
            assert [e['payload']['ordinal'] for e in dispatch] == list(range(len(dispatch)))
            assert all(a['clock']['tick'] <= b['clock']['tick'] for a,b in zip(dispatch, dispatch[1:]))
            first = dispatch[0]['payload']
            if system == 'nes':
                data = rom.read_bytes()
                offset = 16 + (512 if data[6] & 4 else 0) + data[4] * 16384 - 4
                assert first['pc'] == int.from_bytes(data[offset:offset+2], 'little')
            if origin == 'launch_first_instruction':
                if registers and system == 'gba':
                    verify_arm7_registers(parked_cpu, dispatch)
                    if expected:
                        game = [e['payload'] for e in dispatch if e['payload']['pc'] >= 0x08000000]
                        assert len(game) >= len(expected)
                        for row, wanted in zip(game, expected):
                            for key, value in wanted.items():
                                assert row[key] == value, (wanted['pc'], key, row[key], value)
                elif registers:
                    verify_registers(system, parked_cpu, dispatch)
                parked = status['processor_observation']
                assert parked['instruction_ordinal'] == 1 and first['epoch'] == parked['clock_epoch'] == 1
                assert (first['pc'], dispatch[0]['clock']['tick']) == (parked['pc'], parked['clock']['value'])
            return dict(receipt=receipt, first=first, bundle=str(bundle))

        result = dict(rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(), launch=check('launch_first_instruction'))
        if firmware:
            result['firmware_sha256'] = hashlib.sha256(firmware.read_bytes()).hexdigest()
            result['checked_program_instructions'] = len(expected)
        try:
            capture('launch_first_instruction')
        except RuntimeError as error:
            assert 'unsafe_halt' in str(error), str(error)
        else:
            raise AssertionError('accepted progressed launch_first_instruction')
        if system == 'nes':
            over = capture('reset_release', limits={'max_events': 4})
            terminal = json.loads((Path(over['bundle_path'])/'manifest.json').read_bytes())
            assert terminal['terminal']['integrity'] == 'lossy' and terminal['cleanup']['hooks'] == 'released'
            assert subprocess.run([cli, 'verify-instruction-trace', over['bundle_path'],
                                   '--manifest-sha256', over['manifest_sha256']], capture_output=True).returncode
            result['reset'] = check('reset_release')
        (root/'result.json').write_text(json.dumps(result, indent=2)+'\n')
    finally:
        try:
            if launch: mcp.tool('stop', {'launch_id': launch['launch_id']})
        finally:
            mcp.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rom', type=Path, nargs='?')
    parser.add_argument('--gba-banked-fixture', action='store_true',
                        help='generate an ARM/Thumb cartridge and a reset stub to verify every register bank')
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--cli', type=Path, default=ROOT/'target/release/emucap')
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--registers', action='store_true', help='verify the register-bearing class')
    args = parser.parse_args()
    if bool(args.rom) == args.gba_banked_fixture:
        parser.error('select a ROM or --gba-banked-fixture')
    run(args.rom.resolve(strict=True) if args.rom else None, args.output.resolve(), args.cli.resolve(),
        args.mcp.resolve(), args.registers or args.gba_banked_fixture, args.gba_banked_fixture)
