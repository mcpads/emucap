#!/usr/bin/env python3
"""Cross-check a measured interval against its original instruction rows."""
import argparse
import hashlib
import itertools
import json
import subprocess
from pathlib import Path

from instruction_block import decoded_rows

JOINT = {
    "nds_scheduler_instruction": ("arm9", "arm7"),
    "md_scheduler_instruction": ("m68000", "z80"),
    "neogeo_scheduler_instruction": ("m68000", "z80"),
}
CELLS = {
    "dolphin_ppc_instruction_block": 237,
    "ps2_ee_instruction_block": 292,
    "xbox_x86_instruction_block": 145,
    "dreamcast_sh4_instruction_block": 72,
}


def check(cli, manifest, start, end, cpu=None):
    raw = manifest.read_bytes()
    m = json.loads(raw)
    digest = hashlib.sha256(raw).hexdigest()
    cmd = [cli, "measure-instruction-interval", manifest.parent, "--manifest-sha256", digest,
           "--start", str(start), "--end", str(end)]
    if cpu:
        cmd += ["--cpu", cpu]
    receipt = json.loads(subprocess.check_output(cmd))
    cls = receipt["event_class"]
    lane = JOINT[cls].index(cpu) if cls in JOINT else None
    member = next(item for item in m["members"] if item["role"] == "events")
    with (manifest.parent / member["path"]).open() as stream:
        def rows():
            opening = None
            for event in map(json.loads, stream):
                p = event["payload"]
                if event["class"] != cls:
                    if event["class"] in ("snes_instruction_counter_fence", "snes_spc_instruction_counter_fence",
                                          "mesen_instruction_counter_fence") and p["closing"] is False:
                        opening = p["native_count"]
                    continue
                frame, sequence = event["frame"], event["sequence"]
                if cls in CELLS:
                    for ordinal, tick, state in decoded_rows(event, CELLS[cls]):
                        yield frame, sequence, int.from_bytes(state[:4], "little"), tick, ordinal, {"state_le":state.hex()}
                elif lane is None:
                    ordinal = p["ordinal"] + (opening or 0)
                    yield frame, sequence, p["pc"], event["clock"]["tick"], ordinal, p
                elif p["cpu_id"] == lane:
                    yield frame, sequence, p["pc"], p["cpu_tick"], p["local_ordinal"], p

        points = {i: row for i, row in itertools.islice(enumerate(rows()), start, end + 1) if i in (start,end)}
    for key, i in (("start", start), ("end", end)):
        frame, sequence, pc, tick, ordinal, state = points[i]
        result = receipt[key]
        assert (result["index"],result["frame"],result["event_sequence"],result["pc"],result["clock_tick"],result["state"]) == (i,frame,sequence,pc,tick,state)
        if "native_ordinal" in result:
            assert result["native_ordinal"] == ordinal
    assert receipt["tick_delta"] == points[end][3] - points[start][3]
    assert receipt["dispatch_delta"] == end - start
    assert receipt["manifest_sha256"] == digest and receipt["system"] == m["runtime"]["system"]
    if cls == "snes_cpu_dispatch":
        assert receipt["cpu_cycle_delta"] == points[end][5]["cpu_cycle"] - points[start][5]["cpu_cycle"]
    if cls in ("xbox_x86_instruction_block", "n64_rsp_instruction"):
        assert receipt["clock_kind"] == "instruction_count"
        assert "cpu_cycle_delta" not in receipt
    return receipt


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("cli", type=Path)
    p.add_argument("manifest", type=Path)
    p.add_argument("--start", type=int, default=0)
    p.add_argument("--end", type=int, default=1)
    p.add_argument("--cpu")
    args = p.parse_args()
    print(json.dumps(check(args.cli,args.manifest,args.start,args.end,args.cpu), indent=2))
