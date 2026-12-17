"""Rehash physical members and challenge an actual indexed Z80 operand and its owner."""
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
from tempfile import TemporaryDirectory


def check(cli, bundle, rom, owner):
    results={}
    for kind,reason in [('owner','opcode owner or flags differ'),('bank','serviced opcode differs'),
                        ('address','M1 cartridge offset contradicts'),('seal','native opcode row digest differs')]:
        with TemporaryDirectory() as d:
            dest=Path(d)/'bundle'
            shutil.copytree(bundle,dest)
            manifest=dest/'manifest.json'
            m=json.loads(manifest.read_text())
            member,=[e for e in m['members'] if e['role']=='events']
            path=dest/member['path']
            lines=path.read_bytes().splitlines(keepends=True)
            changed=False
            seal=hashlib.sha256()
            for i,line in enumerate(lines):
                event=json.loads(line)
                p=event['payload']
                if event['class']=='sms_program_read_block':
                    raw=bytearray.fromhex(p['data'])
                    for off in range(0,len(raw),40):
                        if not changed and struct.unpack_from('<Q',raw,off+24)[0]==owner and raw[off+39]==9:
                            if kind=='owner':struct.pack_into('<Q',raw,off+24,owner+1)
                            elif kind=='address':raw[off+36]^=1
                            elif kind=='bank':struct.pack_into('<I',raw,off+32,0xe001)
                            else:struct.pack_into('<I',raw,off+32,0x6001);raw[off+38]=0
                            lines[i]=line.replace(p['data'].encode(),raw.hex().encode())
                            changed=True
                            break
                    seal.update(raw)
                elif event['class']=='sms_program_read_fence' and p['closing'] and kind!='seal':
                    lines[i]=line.replace(p['rows_sha256'].encode(),seal.hexdigest().encode())
            assert changed
            body=b''.join(lines)
            assert len(body)==member['bytes']
            path.write_bytes(body)
            member['sha256']=hashlib.sha256(body).hexdigest()
            body=json.dumps(m,separators=(',',':')).encode()
            manifest.write_bytes(body)
            r=subprocess.run([cli,'verify-sms-cartridge-decode',dest,'--manifest-sha256',
                hashlib.sha256(body).hexdigest(),'--rom',rom,'--ordinal',str(owner)],capture_output=True,text=True)
            assert r.returncode and reason in r.stderr,(kind,r.stderr)
            results[kind]=reason
    return results
