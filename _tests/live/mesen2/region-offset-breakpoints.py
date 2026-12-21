#!/usr/bin/env python3
"""Check that a breakpoint on a region other than the CPU bus view matches that region's offset."""
import argparse
import json
import os
from pathlib import Path
import socket

from support import McpProcess, ROOT


def nes_cartridge(path):
    """NROM-128: LDA #$42; STA $0810; JMP $C000. PRG offset 2 runs at $C002."""
    prg = bytearray(0x4000)
    prg[0:8] = bytes.fromhex('a942 8d1008 4c00c0')
    prg[0x3ffa:0x4000] = bytes.fromhex('00c000c000c0')
    path.write_bytes(b'NES\x1a' + bytes([1, 1, 0, 0]) + bytes(8) + prg + bytes(0x2000))


def gb_cartridge(header, path):
    """MBC1: every VBlank calls $4000 in bank 1, then $4000 in bank 2."""
    rom = bytearray(0x10000)
    rom[0x100:0x104] = bytes.fromhex('00c35001')
    rom[0x104:0x134] = header.read_bytes()[0x104:0x134]
    rom[0x134:0x13c] = b'BPOFFSET'
    rom[0x147:0x14a] = bytes([1, 1, 0])
    rom[0x40] = 0xd9
    work = bytearray([0x76])
    for bank in (1, 2):
        work += bytes([0x3e, bank, 0xea, 0x00, 0x20]) + bytes.fromhex('cd0040')
    code = bytes.fromhex('f3 af e00f 3e01 eaffff fb 00') + work + bytes([0x18, (-len(work) - 2) & 255])
    rom[0x150:0x150 + len(code)] = code
    rom[0x4000:0x4003] = bytes.fromhex('06a1c9')
    rom[0x8000:0x8003] = bytes.fromhex('0eb2c9')
    rom[0x14d] = (-sum(rom[0x134:0x14d]) - 25) & 255
    rom[0x14e:0x150] = (sum(rom) & 65535).to_bytes(2, 'big')
    path.write_bytes(rom)


def hits(mcp, system, rom, points, advance):
    launch = mcp.tool('launch', dict(system=system, content_path=str(rom), name=f'offset-{system}',
                      start_frozen=True, display=False, sound=False))
    try:
        ids = {}
        for kind, memory_type, start in points:
            created = mcp.tool('set_breakpoint', dict(kind=kind, memory_type=memory_type, start=start,
                                                      end=start, pause_on_hit=False))
            ids[created['id']] = (kind, memory_type, start)
        mcp.tool('step', advance)
        polled = mcp.tool('poll_events', {})
        assert polled.get('dropped', 0) == 0, polled.get('dropped')
        result = {point: [] for point in points}
        for event in polled.get('events', []):
            if event.get('type') == 'breakpoint_hit':
                result[ids[event['breakpoint_id']]].append(event)
        return result
    finally:
        mcp.tool('stop', {'launch_id': launch['launch_id']})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--gb-header', type=Path, help='a bootable Game Boy cartridge supplying the header logo')
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    summary = {}
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        nes_cartridge(root/'test.nes')
        offset = ('exec', 'nesPrgRom', 2)
        bus = ('exec', 'nesMemory', 0xc002)
        mirror = ('write', 'nesInternalRam', 0x10)
        nes = hits(mcp, 'nes', root/'test.nes', [offset, bus, mirror], dict(unit='instructions', count=30))
        assert len(nes[offset]) == len(nes[bus]) > 0, {key: len(value) for key, value in nes.items()}
        assert {event['address'] for event in nes[offset]} == {2}
        assert {event['pc'] for event in nes[offset]} == {0xc002}
        # The guest writes through the $0810 mirror of internal RAM offset $10.
        assert nes[mirror] and {event['address'] for event in nes[mirror]} == {0x10}
        summary['nes'] = {f'{k[1]}:{k[2]:04X}': len(v) for k, v in nes.items()}
        if args.gb_header:
            gb_cartridge(args.gb_header, root/'test.gb')
            first, second, both = ('exec', 'gbPrgRom', 0x4000), ('exec', 'gbPrgRom', 0x8000), ('exec', 'gameboyMemory', 0x4000)
            gb = hits(mcp, 'gb', root/'test.gb', [first, second, both], dict(unit='frames', count=100))
            assert len(gb[first]) == len(gb[second]) > 0, {key: len(value) for key, value in gb.items()}
            assert len(gb[both]) == len(gb[first]) + len(gb[second])
            assert {event['bank'] for event in gb[first]} == {1} and {event['bank'] for event in gb[second]} == {2}
            assert {event['address'] for event in gb[second]} == {0x8000}
            assert {event['pc'] for event in gb[second]} == {0x4000}
            summary['gb'] = {f'{k[1]}:{k[2]:04X}': len(v) for k, v in gb.items()}
    finally:
        mcp.close()
    print(json.dumps(dict(passed=True, **summary)))


if __name__ == '__main__':
    main()
