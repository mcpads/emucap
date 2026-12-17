"""Mutate an actual banked LD operand after rehashing its physical recording members."""
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


def reject(cli, ref, media, ordinal):
    original=Path(ref['bundle_path'])
    reasons={}
    for kind,reason in [('bank-byte','cartridge byte or bank position differs'),
                        ('wrong-bus','does not follow instruction PC'),
                        ('uncached','non-cartridge')]:
        with TemporaryDirectory() as tmp:
            bundle=Path(tmp)/'bundle'
            shutil.copytree(original,bundle)
            manifest=bundle/'manifest.json'
            data=json.loads(manifest.read_text())
            changed=False
            for member in data['members']:
                if member['role']!='events':
                    continue
                path=bundle/member['path']
                lines=path.read_bytes().splitlines(keepends=True)
                for idx,line in enumerate(lines):
                    event=json.loads(line)
                    row=event['payload']
                    if event['class']!='msx_z80_program_instruction' or row['ordinal']!=ordinal:
                        continue
                    raw=bytearray.fromhex(row['program_reads'])
                    assert raw.hex()=='012161350121210000'
                    if kind=='bank-byte':
                        raw[5:9]=(0x8121).to_bytes(4,'little')
                    elif kind=='wrong-bus':
                        raw[1:3]=(0x8121).to_bytes(2,'little')
                    else:
                        raw[4:9]=bytes(5)
                    # Preserve JSON serialization and exact record size.
                    lines[idx]=line.replace(row['program_reads'].encode(),raw.hex().encode())
                    assert lines[idx]!=line
                    changed=True
                    break
                if changed:
                    body=b''.join(lines)
                    path.write_bytes(body)
                    member['sha256']=sha256(body).hexdigest()
                    break
            assert changed
            body=json.dumps(data,separators=(',',':')).encode()
            manifest.write_bytes(body)
            r=subprocess.run([cli,'verify-msx-cartridge-decode',bundle,'--manifest-sha256',sha256(body).hexdigest(),
                              '--rom',media,'--ordinal',str(ordinal)],capture_output=True,text=True)
            assert r.returncode and reason in r.stderr,(r.returncode,r.stderr)
            reasons[kind]=reason
    return reasons
