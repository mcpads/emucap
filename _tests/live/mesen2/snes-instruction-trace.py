#!/usr/bin/env python3
"""Qualify SNES reset-to-frame dispatch receipts with a loop and a stopped CPU."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess

from support import McpProcess, ROOT, default_binary


def cartridge(path, stopped):
    image = bytearray(32768)
    image[:4] = bytes([0xea, 0x18, 0xdb if stopped else 0x80, 0xfc])
    image[0x7fc0:0x7fd5] = b"EMUCAP DISPATCH TEST "
    image[0x7fd5:0x7fdc] = bytes([0x20, 0, 5, 0, 1, 0x33, 0])
    image[0x7ffc:0x7ffe] = b"\x00\x80"
    image[0x7fdc:0x7fe0] = b"\xff\xff\x00\x00"
    checksum = sum(image) & 0xffff
    image[0x7fdc:0x7fe0] = (checksum ^ 0xffff).to_bytes(2, 'little') + checksum.to_bytes(2, 'little')
    path.write_bytes(image)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=default_binary())
    parser.add_argument('--cli', type=Path, default=ROOT/'target/release/emucap')
    parser.add_argument('--mcp', type=Path, default=ROOT/'target/release/emucap-mcp')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    bundles = root/'bundles'
    bundles.mkdir()
    movie = root/'neutral.movie'
    movie.write_text('0:\n')
    with socket.socket() as reservation:
        reservation.bind(('127.0.0.1', 0))
        port = reservation.getsockname()[1]
    env = dict(os.environ, EMUCAP_EMU_HOME=str(root/'home'), EMUCAP_PORT=str(port),
               EMUCAP_REPO_ROOT=str(ROOT), MESEN_BIN=str(args.binary.resolve(strict=True)))
    mcp = McpProcess(args.mcp.resolve(strict=True), env)
    result = {'hashes': {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
                         for p in (args.binary, args.cli, args.mcp)}, 'runs': []}
    result['adapter_sha256'] = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                                for p in (ROOT/'adapters/mesen2').glob('emucap*.lua')}
    result['native_build'] = json.loads((args.binary.resolve().parent/'emucap-mesen-build.json').read_text())
    reference = None
    try:
        mcp.initialize()
        mcp.tool('bootstrap', {})
        for label in ('loop', 'repeat', 'stopped'):
            stopped = label == 'stopped'
            rom = root/(label+'.sfc')
            cartridge(rom, stopped)
            launch = mcp.tool('launch', dict(content_path=str(rom), system='snes',
                              name='snes-dispatch', execution_profile='repeatable',
                              start_frozen=True, display=False, sound=False))
            try:
                status = mcp.tool('status', {})
                classes = ['frame_boundary', 'snes_instruction_fence', 'snes_cpu_dispatch', 'frame_completed']
                assert set(classes) <= {c['id'] for c in status['recording_capability']['event_classes']}
                def capture(**changes):
                    params = dict(frames=1, origin='reset_release', event_classes=classes,
                                  output_root=str(bundles), input_path=str(movie), require_repeatable=True)
                    return mcp.tool('debug', dict(operation='record_window', known_capability_revision=
                                    status['capability_revision'], arguments={**params, **changes}), timeout=240)
                if stopped:
                    failed = capture(limits={'max_events': 4})
                    manifest = json.loads((Path(failed['bundle_path'])/'manifest.json').read_bytes())
                    assert manifest['terminal']['integrity'] == 'lossy'
                    assert manifest['terminal']['reason'] == 'event_limit_exceeded'
                    assert manifest['cleanup']['hooks'] == 'released'
                    check = subprocess.run([args.cli, 'verify-instruction-trace', failed['bundle_path'],
                                            '--manifest-sha256', failed['manifest_sha256']], capture_output=True)
                    assert check.returncode != 0
                run = capture()
                bundle = Path(run['bundle_path'])
                receipt = json.loads(subprocess.check_output([args.cli, 'verify-instruction-trace', bundle,
                                     '--manifest-sha256', run['manifest_sha256']]))
                manifest = json.loads((bundle/'manifest.json').read_bytes())
                assert manifest['cleanup']['hooks'] == 'released'
                receipt_path = root/(label + '-receipt.json')
                receipt_path.write_text(json.dumps(receipt))
                subprocess.run([args.cli, 'verify-instruction-trace', bundle,
                                '--manifest-sha256', run['manifest_sha256'],
                                '--compare-receipt', receipt_path], check=True, stdout=subprocess.DEVNULL)
                coverage = receipt['producer_coverage']
                assert coverage['status'] == 'native_ordinals' and coverage['first_ordinal'] == 0
                records = [json.loads(line) for line in (bundle/'events/segment-000.ndjson').read_bytes().splitlines()]
                opcodes = [e for e in records if e['class'] == 'snes_cpu_dispatch']
                assert len(opcodes) == receipt['instruction_records'] == coverage['end_ordinal_exclusive']
                assert [e['payload']['ordinal'] for e in opcodes] == list(range(len(opcodes)))
                pcs = [(e['payload']['pc'], e['payload']['opcode']) for e in opcodes]
                cycle = [(0x8000, 0xea), (0x8001, 0x18), (0x8002, 0xdb if stopped else 0x80)]
                assert pcs == (cycle * ((len(pcs)+2)//3))[:len(pcs)]
                projection = [(e['payload']['pc'], e['payload']['cpu_cycle']-opcodes[0]['payload']['cpu_cycle'],
                               e['clock']['tick']-opcodes[0]['clock']['tick']) for e in opcodes]
                if stopped:
                    assert len(opcodes) == 3
                else:
                    assert len(receipt['chunks']) > 1
                    if reference is not None:
                        assert reference == projection
                    reference = projection
                result['runs'].append(dict(label=label, bundle=str(bundle), receipt=receipt))
            finally:
                assert mcp.tool('stop', {'launch_id': launch['launch_id']})['stopped']
    finally:
        mcp.close()
    (root/'result.json').write_text(json.dumps(result, indent=2)+'\n')


if __name__ == '__main__':
    main()
