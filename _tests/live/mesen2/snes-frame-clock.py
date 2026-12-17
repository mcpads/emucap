#!/usr/bin/env python3
"""Show that one-frame SNES windows with the counter fence open and close at scanline 0, cycle 0."""
import argparse
import json
import os
from pathlib import Path
import runpy
import socket

from support import McpProcess, ROOT

CLASSES = ['frame_boundary', 'snes_cpu_instruction', 'snes_interrupt_delivery', 'snes_cpu_dispatch',
           'snes_instruction_counter_fence', 'frame_completed']
FRAME_CLOCKS = (357368, 357364)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--windows', type=int, default=6)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rom = root/'test.sfc'
    runpy.run_path(str(Path(__file__).with_name('snes-window-seam.py')))['cartridge'](rom)
    movie = root/'empty.movie'
    movie.write_text('0:\n')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, EMUCAP_PORT=str(port), EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_REPO_ROOT=str(ROOT))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    closes, lengths = [], []
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        launch = mcp.tool('launch', dict(system='snes', content_path=str(rom), name='frame-clock',
                          execution_profile='repeatable', start_frozen=True, display=False, sound=False))
        try:
            for index in range(args.windows):
                revision = mcp.tool('status', {})['capability_revision']
                arguments = dict(frames=1, origin='next_frame_boundary', event_classes=CLASSES, output_root=str(root))
                if index == 0:
                    arguments.update(origin='reset_release', input_path=str(movie), require_repeatable=True)
                record = mcp.tool('debug', dict(operation='record_window', known_capability_revision=revision,
                                                arguments=arguments))
                rows = [json.loads(line) for line in
                        (Path(record['bundle_path'])/'events/segment-000.ndjson').read_text().splitlines()]
                opened, closed = [row['clock']['tick'] for row in rows if row['class'] == CLASSES[4]]
                ticks = [row['clock']['tick'] for row in rows if row['class'] == 'snes_cpu_instruction']
                state = mcp.tool('get_state', {})
                state = state.get('state', state)
                assert (state['ppu.scanline'], state['ppu.cycle'], state['masterClock']) == (0, 0, closed), state
                assert opened <= ticks[0] and ticks[-1] < closed, (opened, ticks[0], ticks[-1], closed)
                if closes:
                    assert opened == closes[-1], (opened, closes[-1])
                    lengths.append(closed - opened)
                closes.append(closed)
        finally:
            mcp.tool('stop', {'launch_id': launch['launch_id']})
    finally:
        mcp.close()
    assert lengths and set(lengths) <= set(FRAME_CLOCKS), lengths
    print(json.dumps(dict(passed=True, frame_start_clocks=closes, frame_lengths=lengths)))


if __name__ == '__main__':
    main()
