#!/usr/bin/env python3
"""Supply a SNES battery file, let the guest change it, have the host write it, and start from it."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket

from support import McpProcess, ROOT


def cartridge(path):
    """Write a LoROM with 8 KiB of battery RAM that increments its first byte once and then loops."""
    image = bytearray(32768)
    image[:12] = b'\x78\xaf\x00\x00\x70\x1a\x8f\x00\x00\x70\x80\xfe'
    image[0x7fc0:0x7fd5] = b'EMUCAP BATTERY       '
    image[0x7fd5:0x7fdc] = bytes([0x20, 2, 5, 3, 1, 0x33, 0])
    image[0x7ffc:0x7ffe] = b'\x00\x80'
    image[0x7fdc:0x7fe0] = b'\xff\xff\x00\x00'
    checksum = sum(image) & 0xffff
    image[0x7fdc:0x7fe0] = (checksum ^ 0xffff).to_bytes(2, 'little') + checksum.to_bytes(2, 'little')
    path.write_bytes(image)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(mcp, rom, name, battery, root):
    """Launch, advance one frame and return the first battery byte with the launch and written-file facts."""
    arguments = dict(system='snes', content_path=str(rom), name=name, execution_profile='repeatable',
                     start_frozen=True, display=False, sound=False)
    if battery is not None:
        arguments['battery_path'] = str(battery)
    launch = mcp.tool('launch', arguments)
    try:
        status = mcp.tool('status', {})
        mcp.tool('step', dict(unit='frames', count=1))
        first = mcp.tool('read_memory', dict(memory_type='snesSaveRam', address=0, length=1))
        written = mcp.tool('debug', dict(operation='save_battery',
                                         known_capability_revision=status['capability_revision'], arguments={}))
        manifest = None
        if battery is not None:
            movie = root/f'{name}.movie'
            movie.write_text('0:\n')
            record = mcp.tool('debug', dict(operation='record_window',
                              known_capability_revision=status['capability_revision'],
                              arguments=dict(frames=1, origin='reset_release', input_path=str(movie),
                                             event_classes=['frame_boundary', 'frame_completed'],
                                             output_root=str(root), require_repeatable=True)))
            manifest = json.loads((Path(record['bundle_path'])/'manifest.json').read_text())
        return launch, status, first, written, manifest
    finally:
        mcp.tool('stop', {'launch_id': launch['launch_id']})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rom, supplied, carried = root/'battery.sfc', root/'supplied.srm', root/'carried.srm'
    cartridge(rom)
    initial = bytes([0x41]) + bytes(range(1, 256)) * 32 + bytes(31)
    assert len(initial) == 8192
    supplied.write_bytes(initial)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    try:
        mcp.initialize()
        plan = mcp.tool('launch_plan', dict(system='snes', content_path=str(rom)))
        assert plan['battery_contract']['supported'] is True, plan.get('battery_contract')
        launch, status, first, written, manifest = run(mcp, rom, 'battery-supplied', supplied, root)
        expected = bytes([0x42]) + initial[1:]
        assert launch['battery_input'] == dict(bytes=8192, sha256=digest(initial)), launch.get('battery_input')
        assert status['runtime_instance']['battery_input'] == launch['battery_input'], status['runtime_instance']
        assert manifest['runtime']['battery_sha256'] == digest(initial), manifest['runtime']
        assert bytes.fromhex(first['hex'] if isinstance(first, dict) and 'hex' in first else first) == b'\x42', first
        assert written['bytes'] == 8192 and written['sha256'] == digest(expected), written
        assert Path(written['path']).read_bytes() == expected
        carried.write_bytes(expected)

        launch, _, first, written, _ = run(mcp, rom, 'battery-carried', carried, root)
        assert launch['battery_input']['sha256'] == digest(expected)
        assert written['sha256'] == digest(bytes([0x43]) + initial[1:]), written

        launch, status, _, written, _ = run(mcp, rom, 'battery-absent', None, root)
        assert launch.get('battery_input') is None and status['runtime_instance'].get('battery_input') is None
        assert Path(written['path']).read_bytes()[1:] != initial[1:], 'an undeclared battery survived a repeatable launch'
    finally:
        mcp.close()
    print(json.dumps(dict(passed=True, supplied=digest(initial), written=digest(expected))))


if __name__ == '__main__':
    main()
