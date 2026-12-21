"""Reseal same-size field mutations and assert the G2 reader's semantic refusal."""
import hashlib
import json
import shutil
import subprocess
from pathlib import Path


def verify(cli, temp, ref, event_class, fence):
    reasons={}
    for name,kind,field,mask,expected in [
        ("wrong_size",event_class,"length",1,"physical span"),
        ("skipped_chunk",event_class,"part_offset",4,"copy offset"),
        ("wrong_arm_frontier",event_class,"next_arm_ordinal",1,"ARM frontier"),
        ("early_completion",event_class,"scheduler_tick",1,"scheduler deadline"),
        ("lost_status",event_class,"adsusp",16,"Holly completion"),
        ("lost_transfer",fence,"dma_count",1,"closing counts"),
    ]:
        bundle=temp/name/Path(ref["bundle_path"]).name
        shutil.copytree(ref["bundle_path"],bundle)
        manifest_path=bundle/"manifest.json"
        manifest=json.loads(manifest_path.read_bytes())
        member=next(v for v in manifest["members"] if v["role"]=="events")
        path=bundle/member["path"]
        lines=path.read_bytes().splitlines(keepends=True)
        for i,l in enumerate(lines):
            e=json.loads(l)
            p=e["payload"]
            if e["class"]!=kind or (kind==fence and not p["closing"]):
                continue
            if field in ("adsusp","scheduler_tick") and not p["completed"]:continue
            if field=="part_offset" and p["part_offset"]!=256:continue
            p[field]^=mask
            if field=="scheduler_tick":
                start=next(json.loads(v)["payload"]["scheduler_tick"] for v in lines if json.loads(v)["class"]==event_class)
                p[field]=start
            if field=="adsusp":p[field]=32 # same width as normal value 16, with the completion bit clear
            changed=json.dumps(e,separators=(",",":")).encode()+b"\n"
            if len(l)!=len(changed):continue
            lines[i]=changed
            break
        else:raise AssertionError(name)
        data=b"".join(lines)
        member["sha256"]=hashlib.sha256(data).hexdigest()
        path.write_bytes(data)
        encoded=json.dumps(manifest,separators=(",",":")).encode()
        manifest_path.write_bytes(encoded)
        result=subprocess.run([cli,"verify-instruction-trace",bundle,"--manifest-sha256",hashlib.sha256(encoded).hexdigest()],
                             capture_output=True,text=True)
        assert result.returncode and expected in result.stderr,(name,result.stderr)
        reasons[name]=result.stderr.strip()
        shutil.rmtree(bundle.parent)
    return reasons
