#!/usr/bin/env python3
"""Cross-check native pre-replay words, editable bits and per-sample CPU counts."""
import argparse
import importlib
import json
import os
from pathlib import Path
import struct

polls = importlib.import_module('controller-polls')


def program(system):
    """Return machine code, expected selectors/masks, and number of instructions."""
    if system in ('nes', 'snes'):
        width = 8 if system == 'nes' else 12
        code = bytearray()
        for latch in range(2):
            code.extend(bytes.fromhex('a9018d1640a9008d1640'))
            for bit in range(width):
                # Each guest byte preserves a distinct bit of the shifted controller.
                code.extend(bytes.fromhex('ad1640290185') + bytes([0x10 + latch * width + bit]))
        loop = 0x8000 + len(code)
        code.extend(b'\x4c' + loop.to_bytes(2, 'little'))
        return code, [0x4016] * 2, [(1 << width) - 1] * 2, 2 * (4 + 3 * width)
    if system in ('gb', 'gbc'):
        code = bytearray()
        selects = [0x30, 0x20, 0x10, 0]
        for index, select in enumerate(selects):
            # LD A,selector / LDH (P1),A / LDH A,(P1) / LD (RAM),A
            code.extend(bytes([0x3e, select, 0xe0, 0, 0xf0, 0, 0xea, 0x10 + index, 0xc0]))
        return code + bytes.fromhex('18fe'), [0xff00 | s for s in selects], [15] * 4, 16
    if system == 'gba':
        # Read KEYINPUT as a halfword, then its high and low bytes separately.
        words = [0xe59f001c, 0xe59f101c, 0xe1d020b0, 0xe1c120b0,
                 0xe5d02001, 0xe5c12002, 0xe5d02000, 0xe5c12003, 0xeafffffe,
                 0x04000130, 0x02000010]
        return struct.pack('<11I', *words), [0x130, 0x131, 0x131, 0x130], [255, 3, 3, 255], 8
    ports = [0, 0xdc, 0xc0, 0] if system == 'gg' else [0xdc, 0xc0, 0xde, 0xf2]
    code = bytearray([0xf3])
    for index, port in enumerate(ports):
        code.extend(bytes([0xdb, port, 0x32, 0x10 + index, 0xc0]))
    return code + bytes.fromhex('18fe'), ports, [0x80 if p == 0 else 0x3f for p in ports], 9


def guest_words(system, data):
    if system not in ('nes', 'snes'):
        return list(data)
    width = 8 if system == 'nes' else 12
    assert all(bit in (0, 1) for bit in data)
    return [sum(bit << i for i, bit in enumerate(data[n:n + width])) for n in (0, width)]


def verify(system, out, header, binary):
    out.mkdir(parents=True, exist_ok=False)
    code, selectors, masks, steps = program(system)
    rom = out / ('context.' + ('sfc' if system == 'snes' else system))
    polls.cartridge(system, rom, header, code)
    bus, ram, _, entry = polls.PROFILES[system]
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(polls.ROOT), EMUCAP_PORT=str(polls.free_port()),
               EMUCAP_EMU_HOME=str(out / 'home'))
    env.pop('MESEN_BIN', None)
    if binary:
        env['MESEN_BIN'] = str(binary)
    w = polls.Witness(out, env)
    cases = {}
    try:
        w.process.initialize()
        w.call('bootstrap')
        launch = w.call('launch', dict(system='gamegear' if system in ('gg', 'sms') else system,
                                        content_path=str(rom), start_frozen=True, display=False, sound=False))
        try:
            if entry:
                w.call('set_breakpoint', dict(kind='exec', memory_type=bus, start=entry, end=entry, pause_on_hit=True))
                w.call('step', dict(unit='frames', count=500))
                assert any(e.get('pc') == entry for e in w.call('poll_events')['events'])
                w.call('clear_all_breakpoints')
            state = out / 'entry.mss'
            save = dict(path=str(state))
            if w.call('status').get('snapshot_capability', {}).get('kind') == 'instruction_snapshot':
                save['snapshot_key'] = 'poll-context-entry'
            w.call('save_state', save)
            epochs = set()
            for case in ('native', 'replay', 'protected'):
                if case != 'native':
                    w.call('load_state', dict(path=str(state)))
                status = w.call('status')
                assert status['input_poll_capability']['native_poll_context'] is True

                def debug(operation, **arguments):
                    return w.call('debug', dict(operation=operation, arguments=arguments,
                                                known_capability_revision=status['capability_revision']))

                before = debug('read_input_polls')
                assert before['clock_epoch'] not in epochs
                epochs.add(before['clock_epoch'])
                requested = []
                if case != 'native':
                    for i, (row, mask) in enumerate(zip(cases['native'], masks)):
                        value = row['native_word'] & ~mask | ((0x5a5 if i % 2 == 0 else 0xa5a) & mask)
                        requested.append(dict(selector=row['selector'], controller_word=value))
                    if case == 'protected':
                        # Fail after one successful replay and leave all later reads native.
                        protected_bits = 0xffff ^ masks[1]
                        requested[1]['controller_word'] ^= protected_bits & -protected_bits
                    debug('queue_input_poll_replay', **polls.replay_request(system, before, requested))
                w.call('step', dict(unit='instructions', count=steps))
                page = debug('read_input_polls', after_sequence=before['last_sequence'])
                rows = page['entries']
                assert page['dropped_before_cursor'] == page['replay_remaining'] == 0
                assert [r['selector'] for r in rows] == selectors, rows
                assert [r['replay_mask'] for r in rows] == masks
                assert [r['sequence'] for r in rows] == list(range(before['last_sequence'] + 1, page['last_sequence'] + 1))
                assert page['last_sequence'] - before['last_sequence'] == len(selectors)
                opening, closing = before['cursor_observation'], page['cursor_observation']
                assert opening['debugger_generation'] == closing['debugger_generation']
                assert before['generation'] == page['generation'] == launch['launch_id']
                assert before['clock_epoch'] == page['clock_epoch']
                counts = [r['main_cpu_boundary_count'] for r in rows]
                assert counts == sorted(counts)
                assert opening['instruction_ordinal'] <= counts[0] <= counts[-1] <= closing['instruction_ordinal']
                if system == 'gba':
                    assert counts[0] == counts[1] < counts[2] < counts[3], counts
                for i, row in enumerate(rows):
                    assert row['debugger_generation'] == opening['debugger_generation']
                    assert row['clock_epoch'] == page['clock_epoch']
                    assert opening['master_clock'] <= row['clock'] <= closing['master_clock']
                    replayed = case == 'replay' or (case == 'protected' and i == 0)
                    assert row['replayed'] == replayed
                    expected = requested[i]['controller_word'] if replayed else row['native_word']
                    assert row['controller_word'] == expected
                    if case != 'native':
                        assert row['native_word'] == cases['native'][i]['native_word']
                if case == 'protected':
                    assert page['failed_sequence'] == rows[1]['sequence']
                length = (16 if system == 'nes' else 24) if system in ('nes', 'snes') else len(rows)
                data = bytes.fromhex(w.call('read_memory', dict(memory_type=bus, address=ram, length=length))['hex'])
                assert guest_words(system, data) == [row['controller_word'] for row in rows], (data, rows)
                cases[case] = rows
            (out / 'result.json').write_text(json.dumps(dict(system=system, server_build=status['server_build'],
                launch=launch['launch_id'], cases=cases), indent=2))
        finally:
            w.call('stop', dict(launch_id=launch['launch_id']))
    finally:
        w.process.close()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('system', choices=sorted(polls.PROFILES))
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--header-source', type=Path)
    p.add_argument('--binary', type=Path)
    a = p.parse_args()
    if a.system in ('gb', 'gbc', 'gba') and not a.header_source:
        p.error('a bootable fixture header is required')
    verify(a.system, a.output.resolve(), a.header_source, a.binary.resolve(strict=True) if a.binary else None)
