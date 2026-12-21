#!/usr/bin/env python3
"""Read and replay multiple native port 0 latches within one guest frame."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import sys

from support import ROOT
sys.path.insert(0, str(ROOT / '_tests/live'))
from observation_speed import Witness, free_port


# bus memory, RAM result address, exact step count, entry after firmware
PROFILES = {
    'nes': ('nesMemory', 0x10, 14, None),
    'snes': ('snesMemory', 0x10, 14, None),
    'gb': ('gameboyMemory', 0xc010, 8, 0x150),
    'gbc': ('gameboyMemory', 0xc010, 8, 0x150),
    'gba': ('gbaMemory', 0x02000010, 8, 0x080000c0),
    'gg': ('smsMemory', 0xc010, 7, None),
    'sms': ('smsMemory', 0xc010, 7, None),
}


def replay_request(system, cursor, entries):
    request = dict(generation=cursor['generation'], clock_epoch=cursor['clock_epoch'],
                   after_sequence=cursor['last_sequence'], entries=entries)
    if system == 'nes' and 'nes_topology_generation' in cursor:
        request['topology_generation'] = cursor['nes_topology_generation']
    return request


def cartridge(system, path, header, program=None):
    if system in ('gb', 'gbc', 'gba', 'gg', 'sms'):
        image = bytearray(32768)
        if system in ('gb', 'gbc'):
            # Borrow only the boot logo. Never inherit a donor's mapper, save, SGB or color flags.
            with header.open("rb") as source:
                source.seek(0x104)
                logo = source.read(48)
            assert len(logo) == 48
            image[0x104:0x134] = logo
            image[0x100:0x104] = bytes.fromhex('c3500100')
            image[0x134:0x13c] = b'EMU TEST'
            image[0x143] = 0x80 if system == 'gbc' else 0
            image[0x14d] = (-sum(image[0x134:0x14d]) - 25) & 0xff
            # Select buttons, read P1 twice, retain bit zero of each, then poll continuously.
            code = program or bytes.fromhex('3e10e000 f000e601ea10c0 f000e601ea11c0 f00018fc')
            image[0x150:0x150 + len(code)] = code
            image[0x14e:0x150] = bytes(2)
            image[0x14e:0x150] = (sum(image) & 0xffff).to_bytes(2, 'big')
        elif system == 'gba':
            image[:0xc0] = header.read_bytes()[:0xc0]
            # LDRB on KEYINPUT followed by STRB to EWRAM. Last loop keeps reading.
            words = (0xe59f0020, 0xe59f1020, 0xe5d02000, 0xe2022001, 0xe5c12000,
                     0xe5d02000, 0xe2022001, 0xe5c12001, 0xe5d02000, 0xeafffffd,
                     0x04000130, 0x02000010)
            code = program or struct.pack('<12I', *words)
            image[0xc0:0xc0 + len(code)] = code
        else:
            # DI, IN A,(DC), AND 1, LD (RAM),A twice; then repeat IN.
            code = program or bytes.fromhex('f3 dbdce6013210c0 dbdce6013211c0 dbdc18fc')
            image[:len(code)] = code
            image[0x7ff0:0x8000] = b'TMR SEGA' + bytes(7) + bytes([0x6c if system == 'gg' else 0x4c])
            image[0x7ffa:0x7ffc] = (sum(image[:0x7ff0]) & 0xffff).to_bytes(2, 'little')
        path.write_bytes(image)
        return
    # Two falling strobe edges, each followed by one serial read. Retain the
    # first pair in zero page, then keep polling so the bounded ring wraps.
    code = bytearray()
    for result in (0x10, 0x11):
        code.extend(bytes.fromhex('a9018d1640a9008d1640ad1640290185') + bytes([result]))
    loop = 0x8000 + len(code)
    code.extend(bytes.fromhex('a9018d1640a9008d16404c') + loop.to_bytes(2, 'little'))
    image = bytearray(32768)
    code = program or code
    image[:len(code)] = code
    image[-6:] = bytes.fromhex('008000800080')
    if system == 'nes':
        header = b'NES\x1a' + bytes([2, 1]) + bytes(10)
        path.write_bytes(header + image + bytes(8192))
    else:
        image[0x7fc0:0x7fd5] = b'EMUCAP POLL LATCH    '
        image[0x7fd5:0x7fdc] = bytes([0x20, 0, 5, 0, 1, 0x33, 0])
        image[0x7fdc:0x7fe0] = bytes.fromhex('ffff0000')
        checksum = sum(image) & 0xffff
        image[0x7fdc:0x7fe0] = (checksum ^ 0xffff).to_bytes(2, 'little') + checksum.to_bytes(2, 'little')
        path.write_bytes(image)


def verify(system, out, binary, header):
    out.mkdir(parents=True, exist_ok=False)
    ext = 'sfc' if system == 'snes' else system
    rom = out / ('poll.' + ext)
    cartridge(system, rom, header)
    bus, ram, steps, entry = PROFILES[system]
    launch_system = 'gamegear' if system in ('gg', 'sms') else system
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(out / 'home'))
    env.pop('MESEN_BIN', None)
    if binary:
        env['MESEN_BIN'] = str(binary)
    w = Witness(out, env)
    runs = []
    try:
        w.process.initialize()
        w.call('bootstrap')
        for label, words in [('native', []), ('first', [1, 0]), ('repeat', [1, 0]), ('inverse', [0, 1]), ('mismatch', [1, 1])]:
            launch = w.call('launch', dict(system=launch_system, content_path=str(rom), start_frozen=True,
                                           sound=False, display=False))
            try:
                if entry:
                    bp = dict(kind='exec', memory_type=bus, start=entry, end=entry, pause_on_hit=True)
                    w.call('set_breakpoint', bp)
                    w.call('step', {'unit': 'frames', 'count': 500})
                    assert any(e.get('pc') == entry for e in w.call('poll_events')['events'])
                    w.call('clear_all_breakpoints')
                status = w.call('status')
                assert status['input_poll_capability']['port'] == 0
                assert status['input_poll_capability']['cursor_observation'] == 'safe_main_cpu_halt'
                revision = status['capability_revision']

                def debug(method, args, error=False):
                    return w.call('debug', dict(operation=method, arguments=args,
                                                known_capability_revision=revision), error=error)

                origin = debug('read_input_polls', {})
                cursor = origin['last_sequence']
                assert origin['generation'] == launch['launch_id']
                if label != 'native':
                    baseline = runs[0]['entries']
                    samples = [dict(selector=e['selector'], controller_word=(e['controller_word'] & ~1) | bit)
                               for e, bit in zip(baseline, words)]
                    if label == 'mismatch':
                        samples[0]['selector'] ^= 1
                    request = replay_request(system, origin, samples)
                    debug('queue_input_poll_replay', dict(request, generation='wrong'), error=True)
                    debug('queue_input_poll_replay', dict(request, after_sequence=cursor + 1), error=True)
                    debug('queue_input_poll_replay', dict(request, clock_epoch=origin['clock_epoch'] + 1), error=True)
                    if label == 'first':
                        debug('queue_input_poll_replay', request)
                        debug('queue_input_poll_replay', dict(request, entries=[]))
                        assert debug('read_input_polls', {})['replay_remaining'] == 0
                    queued = debug('queue_input_poll_replay', request)
                    assert queued['queued'] == 2
                    debug('queue_input_poll_replay', request, error=True)
                read_steps = []
                if label == 'first':
                    previous = origin
                    for _ in range(steps):
                        w.call('step', {'unit': 'instructions', 'count': 1})
                        page = debug('read_input_polls', {'after_sequence': previous['last_sequence']})
                        before, after = previous['cursor_observation'], page['cursor_observation']
                        assert after['instruction_ordinal'] == before['instruction_ordinal'] + 1
                        assert before['clock_epoch'] == after['clock_epoch'] == page['clock_epoch']
                        assert before['runtime_generation'] == after['runtime_generation'] == page['generation']
                        assert page['dropped_before_cursor'] == 0
                        assert page['last_sequence'] - previous['last_sequence'] == len(page['entries'])
                        for sample in page['entries']:
                            assert before['master_clock'] <= sample['clock'] <= after['master_clock']
                            if status['input_poll_capability'].get('native_poll_context'):
                                assert sample['debugger_generation'] == before['debugger_generation']
                                assert sample['main_cpu_boundary_count'] == before['instruction_ordinal'], (before, sample, after)
                            if sample['replayed']:
                                read_steps.append(dict(pc=before['pc'], next_pc=after['pc'],
                                    ordinal=before['instruction_ordinal'], sequence=sample['sequence']))
                        previous = page
                    expected_pcs = {
                        'nes': [0x800a, 0x801b], 'snes': [0x8007, 0x8018],
                        'gb': [0x154, 0x15b], 'gbc': [0x154, 0x15b],
                        'gba': [0x080000c8, 0x080000d4], 'gg': [1, 8], 'sms': [1, 8],
                    }
                    assert [row['pc'] for row in read_steps] == expected_pcs[system], read_steps
                    first_page = debug('read_input_polls', {'after_sequence': cursor, 'limit': 1})
                    assert first_page['next_sequence'] == cursor + 1 < first_page['last_sequence']
                    assert first_page['last_sequence'] == previous['last_sequence']
                    assert first_page['cursor_observation'] == previous['cursor_observation']
                else:
                    w.call('step', {'unit': 'instructions', 'count': steps})
                history = debug('read_input_polls', {'after_sequence': cursor, 'limit': 2})
                entries = history['entries']
                assert len(entries) == 2 and entries[0]['frame'] == entries[1]['frame'], entries
                assert entries[0]['clock'] < entries[1]['clock'] and history['replay_remaining'] == 0
                assert [e['sequence'] for e in entries] == [cursor + 1, cursor + 2]
                observed = list(bytes.fromhex(w.call('read_memory', dict(
                    memory_type=bus, address=ram, length=2))['hex']))
                if label == 'native':
                    assert not any(e['replayed'] for e in entries)
                    assert observed == [e['controller_word'] & 1 for e in entries]
                elif label == 'mismatch':
                    assert history['failed_sequence'] == cursor + 1 and not any(e['replayed'] for e in entries)
                    assert observed == runs[0]['guest_bytes'], observed
                else:
                    assert history['failed_sequence'] == 0 and all(e['replayed'] for e in entries)
                    assert [e['controller_word'] & 1 for e in entries] == observed == words
                if label == 'repeat':
                    assert [(e['frame'], e['clock']) for e in entries] == [
                        (e['frame'], e['clock']) for e in runs[1]['entries']]
                w.call('step', {'unit': 'frames', 'count': 4})
                wrapped = debug('read_input_polls', {'after_sequence': cursor, 'limit': 1})
                assert wrapped['dropped_before_cursor'] == wrapped['first_available'] - cursor - 1 > 0
                runs.append(dict(label=label, entries=entries, guest_bytes=observed,
                                 read_steps=read_steps, lost=wrapped['dropped_before_cursor']))
            finally:
                w.call('stop', {'launch_id': launch['launch_id']})
    finally:
        w.process.close()
    (out / 'result.json').write_text(json.dumps(dict(system=system, runs=runs,
        rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest()), indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('system', choices=sorted(PROFILES))
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, help='override the managed Mesen executable')
    parser.add_argument('--header-source', type=Path, help='GB/GBC/GBA fixture with a bootable cartridge header')
    args = parser.parse_args()
    if args.system in ('gb', 'gbc', 'gba') and not args.header_source:
        parser.error('this platform requires --header-source')
    verify(args.system, args.output.resolve(), args.binary.resolve(strict=True) if args.binary else None, args.header_source)
