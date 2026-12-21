#!/usr/bin/env python3
"""Run decoder and cached-media witnesses with a local MAME binary and firmware."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('--mame',required=True,type=Path)
p.add_argument('--rompath',required=True)
p.add_argument('--output',required=True,type=Path)
args=p.parse_args()
bin_path=args.mame.resolve()
root=args.output.resolve()
root.mkdir(parents=True,exist_ok=False)
tests = Path(__file__).resolve().parents[3] / "adapters/mame-pc98/tests"
bios_path=';'.join(str(Path(part).resolve()) for part in args.rompath.split(';'))
def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()
def run(name,media=(),env=None):
    directory=root/name
    directory.mkdir()
    code=directory/'guest.bin'
    result=directory/'result.txt'
    debugger=directory/'debugger-init'
    debugger.write_text('go\n')
    subprocess.run(['nasm','-f','bin',str(tests/(name+'.asm')),'-o',str(code)],check=True)
    variables=dict(os.environ,EMUCAP_MAME_PROFILE='pc98',EMUCAP_I386_TEST_CODE=str(code),
                   EMUCAP_I386_TEST_RESULT=str(result),**(env or {}))
    command=[str(bin_path),'pc9801rs','-rompath',bios_path,*media,
             '-debug','-debugger','none','-debugscript',str(debugger),'-autoboot_delay','0',
             '-autoboot_script',str(tests/(name+'.lua')),'-videodriver','dummy','-video','none',
             '-sound','none','-skip_gameinfo','-noreadconfig','-nothrottle','-seconds_to_run','20']
    with (directory/'mame.log').open('wb') as log:
        subprocess.run(command,env=variables,cwd=directory,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=90)
    assert result.read_text().endswith('passed\n'),result.read_text()
run('i386sx-dispatch')
floppy=root/'blank.hdm'
hdd=root/'blank.hdi'
floppy.write_bytes(bytes(77*2*8*1024))
header=bytearray(4096)
size=512*16*4*8
struct.pack_into('<6I',header,8,4096,size,512,16,4,8)
hdd.write_bytes(header+bytes(size))
before=[digest(p) for p in (floppy,hdd)]
run('i386sx-media-write',['-flop1',str(floppy),'-hard',str(hdd)],
    dict(EMUCAP_FLOPPY_FIXTURE=str(floppy),EMUCAP_HDI_FIXTURE=str(hdd)))
after=[digest(p) for p in (floppy,hdd)]
assert all(a!=b for a,b in zip(before,after))
(root/'result.json').write_text(json.dumps(dict(binary_sha256=digest(bin_path),
    input_media_sha256=before,modified_media_sha256=after),indent=2)+'\n')
