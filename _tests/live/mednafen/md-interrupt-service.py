#!/usr/bin/env python3
"""Pair every accepted Mega Drive MC68000 interrupt with its RTE on a generated cartridge."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / '_tests/live/mesen2'))
from support import McpProcess

ENTRY, HBLANK, VBLANK, TRAP = 0x200, 0x300, 0x320, 0x340
HANDLERS = {4: HBLANK, 6: VBLANK}


def fixture(path):
    rom = bytearray(0x10000)
    def long(offset, value): struct.pack_into('>I', rom, offset, value)
    long(0, 0xff8000); long(4, ENTRY)
    long(28 * 4, HBLANK); long(30 * 4, VBLANK); long(32 * 4, TRAP)
    rom[0x100:0x110] = b'SEGA MEGA DRIVE '
    rom[0x110:0x140] = b'EMUCAP INTERRUPT WITNESS'.ljust(48)
    rom[0x150:0x180] = b'EMUCAP INTERRUPT WITNESS'.ljust(48)
    long(0x1a0, 0); long(0x1a4, len(rom) - 1)
    long(0x1a8, 0xff0000); long(0x1ac, 0xffffff)
    rom[0x1f0:0x1f3] = b'JUE'
    # Enable VBlank and HBlank interrupts every 32 lines, take TRAP #0, then STOP between interrupts.
    code = bytes.fromhex('33fc 8174 00c0 0004 33fc 8014 00c0 0004 33fc 8a1f 00c0 0004'
                         '46fc 2000 4e40 4e72 2000 60fa')
    rom[ENTRY:ENTRY + len(code)] = code
    rom[HBLANK:HBLANK + 4] = bytes.fromhex('5281 4e73')   # ADDQ.L #1,D1; RTE
    rom[VBLANK:VBLANK + 4] = bytes.fromhex('5282 4e73')   # ADDQ.L #1,D2; RTE
    rom[TRAP:TRAP + 2] = bytes.fromhex('4e73')
    struct.pack_into('>H', rom, 0x18e, sum(struct.unpack('>' + 'H' * ((len(rom) - 0x200) // 2), rom[0x200:])) & 0xffff)
    path.write_bytes(rom)
    return ENTRY + len(code) - 2   # the BRA after STOP: the PC every STOP-time interrupt saves


def check(service, clock, stopped_pc):
    assert service['format'] == 'm68000_interrupt_service_v1' and service['valid'], service
    assert service['domain'] == 'md.m68k_clock' and service['capacity'] == 16
    assert service['accepted'] == clock['interrupts'] > 0, (service['accepted'], clock)
    interrupts, returns = service['interrupts'], service['rte']
    assert [row['index'] for row in interrupts] == list(range(service['first_retained_accepted'], service['accepted']))
    assert [row['index'] for row in returns] == list(range(service['first_retained_return'], service['returns']))
    # One RTE leaves the TRAP handler; a stop inside a handler leaves its RTE pending.
    assert service['returns'] - service['accepted'] in (0, 1), service
    durations = set()
    for row in interrupts:
        level = row['level']
        assert row['vector'] == 24 + level and row['handler_pc'] == HANDLERS[level], row
        assert row['handler_sr'] & 0x2700 == 0x2000 | level << 8, row
        assert (row['saved_sr'] >> 8 & 7) < level and row['saved_sr'] & 0x2000, row
        assert row['frame'] == 0xff8000 - 6 and row['pc'] == stopped_pc, row
        durations.add(row['end_tick'] - row['start_tick'])
        later = [r for r in returns if r['cpu_ordinal'] >= row['next_cpu_ordinal']]
        if not later:
            assert row is interrupts[-1], row
            continue
        rte = later[0]
        assert rte['cpu_ordinal'] == row['next_cpu_ordinal'] + 1, (row, rte)
        assert rte['frame'] == row['frame'] and rte['return_pc'] == row['pc'], (row, rte)
        assert rte['sr'] == row['handler_sr'] and rte['restored_sr'] == row['saved_sr'], (row, rte)
        assert rte['end_tick'] > row['end_tick'], (row, rte)
    assert len(durations) == 1 and min(durations) > 0, durations
    assert {row['level'] for row in interrupts} == {4, 6}, interrupts
    return dict(accepted=service['accepted'], returns=service['returns'], service_clocks=durations.pop(),
                levels={str(level): sum(row['level'] == level for row in interrupts) for level in (4, 6)})


def run(binary, mcp_binary, out, rom, stopped_pc):
    out.mkdir()
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        port = listener.getsockname()[1]
    conditions = hashlib.sha256((ROOT / 'adapters/mednafen/md-repeatable-profile.json').read_bytes()).hexdigest()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / 'home'), EMUCAP_START_FROZEN='1', EMUCAP_HEADLESS='1',
               MEDNAFEN_SOUND='0', EMUCAP_POST_CONNECT_GRACE='0', MEDNAFEN_BIN=str(binary),
               EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_SESSION_ID='md-interrupt-service',
               EMUCAP_EXECUTION_PROFILE='repeatable', EMUCAP_REPEATABLE_PROFILE_ID='mednafen_md_repeatable',
               EMUCAP_REPEATABLE_CONDITIONS_SHA256=conditions)
    mcp = McpProcess(mcp_binary, env, out / 'mcp.log')
    launch_id = None
    try:
        mcp.initialize(); mcp.tool('bootstrap', {})
        launch_id = mcp.tool('launch', dict(system='md', content_path=str(rom), name='md-interrupt-service',
                             display=False, sound=False, start_frozen=True, execution_profile='repeatable'))['launch_id']
        entry = mcp.tool('get_state', {})['md_interrupt_service']
        assert entry['accepted'] == entry['returns'] == 0 and entry['valid'], entry
        mcp.tool('step', dict(unit='frames', count=3))
        state = mcp.tool('get_state', {})
        result = check(state['md_interrupt_service'], state['processor_observation']['clock'], stopped_pc)
        result['events'] = dict(interrupts=state['md_interrupt_service']['interrupts'], rte=state['md_interrupt_service']['rte'])

        # Stop on the VBlank handler's first instruction: the newest service names that dispatch.
        breakpoint = mcp.tool('set_breakpoint', dict(memory_type='cpu', kind='exec', start=VBLANK, end=VBLANK, pause_on_hit=True))
        mcp.tool('step', dict(unit='frames', count=1))
        parked = mcp.tool('get_state', {})
        newest = parked['md_interrupt_service']['interrupts'][-1]
        position = parked['scheduler_position']
        assert newest['handler_pc'] == VBLANK and newest['level'] == 6, newest
        assert newest['next_cpu_ordinal'] == position['m68k_ordinal'], (newest, position)
        assert parked['md_interrupt_service']['accepted'] - parked['md_interrupt_service']['returns'] == 0, parked['md_interrupt_service']
        mcp.tool('clear_breakpoint', dict(id=breakpoint['id']))

        saved = out / 'handler.mcs'
        mcp.tool('save_state', dict(path=str(saved)))
        mcp.tool('load_state', dict(path=str(saved)))
        restored = mcp.tool('get_state', {})['md_interrupt_service']
        assert restored['accepted'] == restored['returns'] == 0 and restored['valid'], restored
        assert restored['epoch'] > parked['md_interrupt_service']['epoch'], (restored, parked['md_interrupt_service'])
        mcp.tool('step', dict(unit='instructions', count=2))
        after = mcp.tool('get_state', {})['md_interrupt_service']
        assert after['accepted'] == 0 and after['returns'] == 1, after
        assert after['rte'][0]['return_pc'] == stopped_pc and after['rte'][0]['frame'] == 0xff8000 - 6, after
        return result
    finally:
        try:
            if launch_id:
                mcp.tool('stop', dict(launch_id=launch_id))
        finally:
            mcp.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=ROOT / 'adapters/mednafen/work/mednafen/src/mednafen')
    parser.add_argument('--mcp', type=Path, default=ROOT / 'target/release/emucap-mcp')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / 'interrupt.bin'
    stopped_pc = fixture(rom)
    runs = [run(args.binary.resolve(), args.mcp.resolve(), out / name, rom, stopped_pc) for name in ('launch-a', 'launch-b')]
    assert runs[0] == runs[1], runs
    result = dict(passed=True, binary_sha256=hashlib.sha256(args.binary.resolve().read_bytes()).hexdigest(), **runs[0])
    (out / 'result.json').write_text(json.dumps(result, indent=2))
    print(json.dumps({key: result[key] for key in ('passed', 'accepted', 'returns', 'service_clocks', 'levels')}))


if __name__ == '__main__':
    main()
