"""Check guest RTC syscalls, reset, load and profile mismatch. Requires websocket-client."""
import argparse
import base64
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import time

import websocket

ROOT = Path(__file__).resolve().parents[3]
UNIX_EPOCH_US = 62_135_596_800_000_000
FIXED_SECONDS = 946_684_800


def read_clocks(call, trace, fixed, boot_window, elapsed):
    """Read the guest registers just before it waits for the next VBlank."""
    opening = trace("position")
    trace("start", frame=int(opening["frame"]), limit=400000)
    call("emucap.frameStep", count=1)
    count = trace("finish")["count"]
    samples = []
    for offset in range(0, count, 256):
        rows = min(256, count - offset)
        part = trace("part", offset=offset, count=rows)
        data = base64.b64decode(part["base64"], validate=True)
        assert len(data) == rows * 888
        for i in range(0, len(data), 888):
            if struct.unpack_from("<I", data, i+20)[0] != 0x34040001:
                continue
            utc, local, returned, stored = struct.unpack_from("<QQII", data, i+56+16*4)
            assert returned == stored, (returned, stored)
            seconds = (utc - UNIX_EPOCH_US) // 1_000_000
            if fixed:
                assert utc == local and seconds == FIXED_SECONDS + elapsed, (utc, local)
                assert returned == seconds, ("sceKernelLibcTime", returned, seconds)
            else:
                # The ordinary kernel and RTC sample the wall clock separately at boot.
                start, end = boot_window
                assert start <= returned <= end, (returned, boot_window)
                assert start <= seconds <= end, (seconds, boot_window)
            samples.append([utc, local, returned, stored])
    trace("clear")
    assert samples
    return samples


def trial(native, rom, folder, label, tz, fixed, foreign=None, prior_fixed=None):
    root = folder / label
    root.mkdir()
    token=secrets.token_hex(24)
    with socket.socket() as s:
        s.bind(("127.0.0.1",0))
        port=s.getsockname()[1]
    env={**os.environ,"TZ":tz,"HOME":str(root),"EMUCAP_PPSSPP_MEMSTICK":str(root/"stick"),
         "EMUCAP_PPSSPP_RTC_MODE":"fixed" if fixed else "",
         "EMUCAP_PPSSPP_GUEST_DISPATCH":"1","EMUCAP_NATIVE_DEBUG_TOKEN":token,
         "EMUCAP_PPSSPP_ASSET_ROOT":str(native.parent/"assets")}
    started = int(time.time())
    with (root/"host.log").open("wb") as log:
        process=subprocess.Popen([native,"--cpu=interpreter","--graphics=software",f"--debugger={port}",rom],
                                 env=env,stdout=log,stderr=log)
    ws=None
    try:
        for _ in range(200):
            try:
                ws=websocket.create_connection(f"ws://127.0.0.1:{port}/debugger",timeout=20,
                    subprotocols=["debugger.ppsspp.org"],origin="https://emucap.invalid",
                    header=["Authorization: Bearer "+token])
                break
            except OSError:
                if process.poll() is not None:
                    raise RuntimeError((root/"host.log").read_text())
                time.sleep(.05)
        assert ws is not None
        seq=0
        def call(event, **params):
            nonlocal seq
            seq+=1
            ws.send(json.dumps({"event":event,"ticket":str(seq),**params}))
            while True:
                msg=json.loads(ws.recv())
                if msg.get("ticket")==str(seq):
                    if msg["event"]=="error":
                        raise RuntimeError(msg["message"])
                    return msg
        def trace(cmd,**params):
            return call("emucap.allegrexTrace",command=cmd,**params)
        def entry():
            for _ in range(200):
                v=trace("available")
                if v["available"] and v["inactive_cpu"]:
                    assert v["power_on_timeline"] and v["next_ordinal"]=="0" and v["ticks"]=="0" and v["frame"]==0
                    assert v["rtc_fixed"]==fixed
                    if fixed:
                        assert (v["rtc_base_seconds"],v["rtc_base_microseconds"],v["system_timezone_minutes"],v["system_dst"])==(946684800,0,0,False)
                    return v
                time.sleep(.01)
            raise AssertionError("CPU did not park")
        first=entry()
        boot_window = (started, int(time.time()))
        if fixed:
            call("replay.time.set",value=946684800)
            try:
                call("replay.time.set",value=946684801)
            except RuntimeError as error:
                assert "fixed guest rtc" in str(error).lower()
            else:
                raise AssertionError("debugger acknowledged an incompatible RTC seed")
            assert call("replay.time.get")["value"]==946684800
        save=root/"entry.state"
        call("savestate.save",path=str(save))
        if foreign:
            try:
                call("savestate.load",path=str(foreign))
            except RuntimeError as error:
                assert str(error) == "emucap state preflight rejected", str(error)
                parked = entry()
                assert parked["pc"] == first["pc"]
                assert parked["clock_epoch"] == first["clock_epoch"]
                return save,{"mismatch_rejected":str(error)}
            raise AssertionError("accepted a state from an incompatible RTC mode")
        def sample(frames=2, elapsed=0):
            call("emucap.frameStep", count=frames)
            return read_clocks(call, trace, fixed, boot_window, elapsed)

        clocks = {"boot": sample()}
        if fixed:
            clocks["advanced"] = sample(60, 1)
            later = root / "later.state"
            call("savestate.save", path=str(later))
            clocks["second"] = sample(60, 2)
            call("savestate.load", path=str(later))
            clocks["resumed"] = sample(60, 2)
            assert clocks["resumed"] == clocks["second"]
        call("savestate.load",path=str(save))
        loaded=trace("available")
        assert not loaded["power_on_timeline"] and loaded["clock_epoch"]!=first["clock_epoch"]
        clocks["load"] = sample()
        assert clocks["load"] == clocks["boot"]
        if prior_fixed:
            assert fixed
            prior = root / "prior.state"
            shutil.copyfile(prior_fixed, prior)
            call("savestate.load", path=str(prior))
            clocks["prior"] = sample()
            assert clocks["prior"] == clocks["boot"]
        call("game.reset")
        reset=entry()
        assert reset["pc"]==first["pc"] and reset["clock_epoch"]!=loaded["clock_epoch"]
        if fixed:
            clocks["reset"] = sample()
            assert clocks["reset"] == clocks["boot"]
        ticks = [row[:2] for row in clocks["boot"]]
        return save,dict(guest_ticks=ticks,clocks=clocks,first=first,loaded=loaded,reset=reset)
    finally:
        if ws: ws.close(timeout=1)
        process.terminate()
        try:process.wait(5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


if __name__=="__main__":
    if not __debug__:
        raise SystemExit("This test requires Python assertions")
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("source","native","out"):
        parser.add_argument("--"+name,type=Path,required=True)
    parser.add_argument("--prior-fixed", type=Path,
                        help="entry save for the same RTC guest produced by an earlier fixed build")
    args=parser.parse_args()
    args.out.mkdir(parents=True)
    rom=args.out/"rtc.prx"
    subprocess.run([sys.executable,ROOT/"_tests/native/psp-dispatch-fixture.py","--rtc","--source",args.source,"--output",rom],check=True)
    fixed,a=trial(args.native,rom,args.out,"fixed-asian","Asia/Seoul",True,prior_fixed=args.prior_fixed)
    _,b=trial(args.native,rom,args.out,"fixed-american","America/New_York",True,prior_fixed=args.prior_fixed)
    assert a["clocks"]==b["clocks"]
    normal,c=trial(args.native,rom,args.out,"ordinary","Asia/Seoul",False)
    assert c["first"]["rtc_base_seconds"]!=946684800
    _,d=trial(args.native,rom,args.out,"wall-reader","UTC",False,fixed)
    _,e=trial(args.native,rom,args.out,"fixed-reader","UTC",True,normal)
    (args.out/"result.json").write_text(json.dumps(dict(asian=a,american=b,wall=c,mismatch=[d,e]),indent=2)+"\n")
