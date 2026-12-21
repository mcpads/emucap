#!/usr/bin/env python3
"""Compare two consecutive SNES instruction windows of one launch with one two-frame window."""
import argparse
import json
import os
from pathlib import Path
import socket

from support import McpProcess, ROOT

CLASSES = ['frame_boundary', 'snes_cpu_instruction', 'frame_completed']


def cartridge(path):
    """Write a LoROM that never waits, so an instruction is pending at every frame boundary."""
    image = bytearray(32768)
    image[:4] = b'\x78\x1a\x80\xfd'
    image[0x7fc0:0x7fd5] = b'EMUCAP WINDOW SEAM   '
    image[0x7fd5:0x7fdc] = bytes([0x20, 0, 5, 0, 1, 0x33, 0])
    image[0x7ffc:0x7ffe] = b'\x00\x80'
    image[0x7fdc:0x7fe0] = b'\xff\xff\x00\x00'
    checksum = sum(image) & 0xffff
    image[0x7fdc:0x7fe0] = (checksum ^ 0xffff).to_bytes(2, 'little') + checksum.to_bytes(2, 'little')
    path.write_bytes(image)


def instructions(bundle):
    manifest = json.loads((Path(bundle)/'manifest.json').read_text())
    assert manifest['terminal']['integrity'] == 'complete' and manifest['counters']['dropped'] == 0, manifest['terminal']
    rows = [json.loads(line) for line in (Path(bundle)/'events/segment-000.ndjson').read_text().splitlines()]
    return [row['payload'] for row in rows if row['class'] == 'snes_cpu_instruction']


def capture(mcp, rom, root, name, windows):
    launch = mcp.tool('launch', dict(system='snes', content_path=str(rom), name=name,
                      execution_profile='repeatable', start_frozen=True, display=False, sound=False))
    try:
        result = []
        for index, (origin, frames) in enumerate(windows):
            revision = mcp.tool('status', {})['capability_revision']
            arguments = dict(frames=frames, origin=origin, event_classes=CLASSES, output_root=str(root))
            if origin == 'reset_release':
                movie = root/f'{name}-{index}.movie'
                movie.write_text(''.join(f'{offset}:\n' for offset in range(frames)))
                arguments.update(input_path=str(movie), require_repeatable=True)
            record = mcp.tool('debug', dict(operation='record_window', known_capability_revision=revision,
                                            arguments=arguments))
            result.append(instructions(record['bundle_path']))
        return result
    finally:
        mcp.tool('stop', {'launch_id': launch['launch_id']})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rom = root/'test.sfc'
    cartridge(rom)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        first, second = capture(mcp, rom, root, 'seam-split',
                                [('reset_release', 1), ('next_frame_boundary', 1)])
        whole, = capture(mcp, rom, root, 'seam-whole', [('reset_release', 2)])
    finally:
        mcp.close()
    joined = first + second
    print(json.dumps(dict(first=len(first), second=len(second), whole=len(whole))), flush=True)
    assert whole[:len(first)] == first, 'first window differs from the whole capture'
    assert joined == whole, dict(missing=len(whole) - len(joined), expected=whole[len(first)], observed=second[0])
    print(json.dumps(dict(passed=True, instructions=len(whole))))


if __name__ == '__main__':
    main()
