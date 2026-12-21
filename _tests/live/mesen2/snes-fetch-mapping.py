#!/usr/bin/env python3
"""Check actual SNES opcode fetches against banked PRG bytes and the exact input file."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess

from support import McpProcess, ROOT, default_binary


def build_cartridge(path, extended, prefix_bytes):
    image = bytearray(0x800000 if extended else 0x10000)
    reset_offset = 0x408000 if extended else 0
    other_offset = 0x8000
    bank = 0xc0 if extended else 1
    mirror = 0x80 if extended else 0x81
    # Both banks begin with SEI. Only the observed mapping distinguishes the copies.
    image[reset_offset:reset_offset + 5] = bytes([0x78, 0x5c, 0, 0x80, bank])
    # Jump to the mirror of this bank, store STP in WRAM, then execute it.
    code = bytes([0x78, 0x5c, 5, 0x80, mirror, 0xa9, 0xdb, 0x8f, 0, 0x10, 0x7e,
                  0x5c, 0, 0x10, 0x7e])
    image[other_offset:other_offset + len(code)] = code
    header = reset_offset + 0x7fc0
    image[header:header + 21] = b'EMUCAP FETCH MAP TEST'
    image[header+21:header+28] = bytes([0x35 if extended else 0x20, 0,
                                        13 if extended else 6, 0, 1, 0x33, 0])
    image[header+60:header+62] = bytes([0, 0x80])
    checksum = (sum(image) + 510) & 0xffff
    image[header+28:header+32] = (checksum ^ 0xffff).to_bytes(2, 'little') + checksum.to_bytes(2, 'little')
    path.write_bytes(bytes([0xa5]) * prefix_bytes + image)
    return [(0x8000, reset_offset), (0x8001, reset_offset+1),
            (bank << 16 | 0x8000, other_offset), (bank << 16 | 0x8001, other_offset+1),
            *[(mirror << 16 | 0x8000 | pos, other_offset+pos) for pos in (5, 7, 11)]]


def qualify(mcp, cli, directory, extended, prefix):
    directory.mkdir()
    rom = directory / ('fixture.smc' if prefix else 'fixture.sfc')
    expected = build_cartridge(rom, extended, prefix)
    raw = rom.read_bytes()
    launch = mcp.tool('launch', dict(content_path=str(rom), system='snes', execution_profile='repeatable',
                                      start_frozen=True, display=False, sound=False))
    try:
        status = mcp.tool('status', {})
        bundles = directory / 'bundles'
        bundles.mkdir()
        args = dict(output_root=str(bundles), frames=1, origin='reset_release',
                    event_classes=['frame_boundary', 'snes_instruction_counter_fence', 'snes_cpu_dispatch',
                                   'snes_content_read', 'frame_completed'])
        run = mcp.tool('debug', dict(operation='record_window', known_capability_revision=status['capability_revision'],
                                     arguments=args), timeout=180)
        bundle = Path(run['bundle_path'])
        proof = json.loads(subprocess.check_output([cli, 'verify-instruction-trace', bundle,
                                                   '--manifest-sha256', run['manifest_sha256']]))
        assert proof['producer_coverage']['status'] == 'native_ordinals'
        manifest = json.loads((bundle / 'manifest.json').read_bytes())
        profile = manifest['runtime']['execution_profile']
        assert profile == launch['execution_profile'] and profile['id'] == 'mesen_snes_repeatable'
        content = manifest['runtime']['content']
        assert content['sha256'] == hashlib.sha256(raw).hexdigest() and content['bytes'] == len(raw)
        events_path = next(m['path'] for m in manifest['members'] if m['role'] == 'events')
        events = [json.loads(line) for line in (bundle / events_path).read_bytes().splitlines()]
        reads = [e for e in events if e['class'] == 'snes_content_read']
        fetches = [e for e in reads if e['payload']['operation'] == 2]  # Mesen ExecOpCode
        dispatch = [e for e in events if e['class'] == 'snes_cpu_dispatch']
        assert len(dispatch) == proof['instruction_records'] == len(expected) + 1
        assert [(e['payload']['bus_address'], e['payload']['content_offset']) for e in fetches] == expected
        for event in reads:
            p = event['payload']
            assert p['value'] == raw[prefix + p['content_offset']]
        for index, fetch in enumerate(fetches):
            before, after = dispatch[index:index+2]
            p = fetch['payload']
            assert (p['bus_address'], p['value']) == (before['payload']['pc'], before['payload']['opcode'])
            assert before['sequence'] < fetch['sequence'] < after['sequence']
            assert before['clock']['tick'] <= fetch['clock']['tick'] <= after['clock']['tick']
        assert (dispatch[-1]['payload']['pc'], dispatch[-1]['payload']['opcode']) == (0x7e1000, 0xdb)
        lookup_cmd = [cli, 'lookup-snes-prg-fetch', bundle, '--manifest-sha256', run['manifest_sha256'],
                      '--rom', rom]
        layout = ['--copier-header'] if prefix else []
        for address, prg_offset in expected + [(0x7e1000, None)]:
            facts = json.loads(subprocess.check_output([*lookup_cmd, *layout, '--address', hex(address)]))
            assert facts['verified_prg_reads'] == len(reads)
            assert facts['media_sha256'] == content['sha256']
            locations = facts['opcode_locations']
            if prg_offset is None:
                assert locations == []
            else:
                assert len(locations) == 1
                location = locations[0]
                assert (location['prg_offset'], location['file_offset'], location['occurrences']) == (
                    prg_offset, prefix + prg_offset, 1)
        wrong_layout = [] if prefix else ['--copier-header']
        assert subprocess.run([*lookup_cmd, *wrong_layout, '--address', '0x8000'], capture_output=True).returncode != 0
        altered = bytearray(raw)
        altered[-1] ^= 1  # change a byte outside the executed program
        other = directory / 'other.sfc'
        other.write_bytes(altered)
        assert subprocess.run([*lookup_cmd[:-1], other, *layout, '--address', '0x8000'], capture_output=True).returncode != 0
        return dict(content=content, manifest_sha256=run['manifest_sha256'], bundle=str(bundle),
                    instructions=len(dispatch), prg_reads=len(reads), prg_opcode_fetches=len(fetches),
                    copier_header_bytes=prefix, addresses_and_prg_offsets=expected)
    finally:
        mcp.tool('stop', {'launch_id': launch['launch_id']})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--binary', type=Path, default=default_binary())
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--cli', type=Path, default=ROOT/'target/release/emucap')
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(root/'home'),
               EMUCAP_PORT=str(port), MESEN_BIN=str(args.binary.resolve(strict=True)))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        result = {}
        for name, extended, prefix in [('lorom', False, 0), ('exhirom', True, 0), ('exhirom-smc', True, 512)]:
            result[name] = qualify(mcp, args.cli, root/name, extended, prefix)
        (root/'result.json').write_text(json.dumps(result, indent=2) + '\n')
    finally:
        mcp.close()


if __name__ == '__main__':
    main()
