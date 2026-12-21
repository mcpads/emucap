#!/usr/bin/env python3
"""Cross the former PPU counter rollover with one managed GB or GBA generation."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket

from support import ROOT, McpProcess, default_binary


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system',choices=['gb','gba'],required=True)
    parser.add_argument('--rom',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    out=args.output.resolve();out.mkdir(parents=True,exist_ok=False)
    sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
    env=dict(os.environ,EMUCAP_EMU_HOME=str(out/'home'),EMUCAP_PORT=str(port),
        MESEN_BIN=str(default_binary()),EMUCAP_REPO_ROOT=str(ROOT),EMUCAP_SESSION_ID='counter-endurance')
    mcp=McpProcess(ROOT/'target/release/emucap-mcp',env,out/'mcp.log')
    rows=[];launch_id=None
    def call(name,params=None):
        result=mcp.tool(name,params or {},timeout=280)
        rows.append(dict(method=name,params=params,result=result))
        (out/'requests.json').write_text(json.dumps(rows,indent=2))
        return result
    try:
        mcp.initialize();call('bootstrap')
        launched=call('launch',dict(system=args.system,content_path=str(args.rom.resolve()),
            name='counter-endurance',start_frozen=True,display=False,sound=False))
        launch_id=launched['launch_id'];initial=call('status')
        revision=call('debug',{'operation':'describe'})['capability_revision']
        call('debug',dict(operation='execution_speed',known_capability_revision=revision,
            arguments={'mode':'unlimited'}))
        targets=[5000,7500,7600,7645,7646,8000] if args.system=='gba' else [5000,10000,15000,20000,25000,30000,30580,30581,31000]
        completed=0
        for target in targets:
            count=target-completed
            result=call('step',{'unit':'frames','count':count})
            assert result['status']=='completed' and result['count']==count and result['state']=='frozen',result
            completed=target
            state=call('status');assert state['state']=='frozen'
            assert state['emulator_identity']['launch_id']==launch_id
            print(f'{args.system}: {completed} frames, same generation frozen',flush=True)
        call('get_state')
        result=call('step',{'unit':'instructions','count':3})
        assert result['status']=='completed' and result['count']==3
        hashes={str(p):hashlib.sha256(p.read_bytes()).hexdigest() for p in [args.rom.resolve(),default_binary(),ROOT/'target/release/emucap-mcp']}
        (out/'result.json').write_text(json.dumps(dict(passed=True,frames=completed,
            system=args.system,identity=initial['emulator_identity'],hashes=hashes),indent=2))
    finally:
        try:
            if launch_id:call('stop',{'launch_id':launch_id})
        finally:mcp.close()


if __name__=='__main__':main()
