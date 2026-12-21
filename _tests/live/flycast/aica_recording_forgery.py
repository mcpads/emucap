"""Reseal changed ARM pipeline and transfer fields, exercising the independent offline reader."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess


def verify(cli, root, ref, row, transfer, fence):
    results={}
    for label,cls,field,message in [
        ("pipeline",row,"gpr_le","pipeline PC"),
        ("condition",row,"cpsr","condition or status"),
        ("transfer_frontier",transfer,"next_arm_ordinal","ARM7 frontier"),
        ("stored_word",transfer,"stored","wave RAM"),
        ("lost_upload",fence,"uploads","closing count"),
    ]:
        source=Path(ref["bundle_path"])
        copy=root/label/source.name
        shutil.copytree(source,copy)
        manifest_path=copy/"manifest.json"
        m=json.loads(manifest_path.read_bytes())
        member=next(v for v in m["members"] if v["role"]=="events")
        file=copy/member["path"]
        rows=file.read_bytes().splitlines(keepends=True)
        for i,line in enumerate(rows):
            e=json.loads(line)
            p=e["payload"]
            if e["class"]!=cls or (cls==fence and not p["closing"]):
                continue
            if label=="condition":
                if p["pc"]!=16: continue
                # Both N/Z flips on a conditionally executed native EQ. Keep decimal width.
                p[field]^=3<<30
            elif label=="pipeline":
                gpr=bytearray.fromhex(p[field])
                gpr[-4]^=4
                p[field]=gpr.hex()
            else:
                p[field]^=1
            changed=json.dumps(e,separators=(",",":")).encode()+b"\n"
            if len(changed)!=len(line):
                continue
            rows[i]=changed
            break
        else: raise AssertionError(label)
        data=b"".join(rows)
        file.write_bytes(data)
        member["sha256"]=hashlib.sha256(data).hexdigest()
        encoded=json.dumps(m,separators=(",",":")).encode()
        manifest_path.write_bytes(encoded)
        checked=subprocess.run([cli,"verify-instruction-trace",copy,"--manifest-sha256",hashlib.sha256(encoded).hexdigest()],
                               capture_output=True,text=True)
        assert checked.returncode and message in checked.stderr,(label,checked.stderr)
        results[label]=checked.stderr.strip()
        shutil.rmtree(copy.parent)
    return results
