#!/usr/bin/env python3
"""Check semantic rejection after recomputing member, manifest and in-frame native row digests."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()


def check(cli, bundle, pin):
    return subprocess.run([cli, "verify-instruction-trace", bundle, "--manifest-sha256", pin],
                          capture_output=True, text=True)


def mutate(events, scenario):
    block = "gba_arm7tdmi_irq_block"
    index, row = next((i, r) for i, r in enumerate(events) if r["class"] == block
                      and r["payload"]["rows"] >= 2)
    frame = row["frame"]
    payload = row["payload"]
    data = bytearray.fromhex(payload["data"])
    entry = next(i for i in range(0, len(data), 65) if data[i + 64] == 0)
    returning = next(i for i in range(0, len(data), 65) if data[i + 64] == 1)
    cpu = [r for r in events if r["class"] == "gba_arm7tdmi_dispatch"]
    first = next(r["payload"]["fetches"] for r in events if r["class"] == "gba_arm7tdmi_irq_fence")
    owner = struct.unpack_from("<Q", data, returning + 24)[0]
    if scenario == "wrong-owner":
        data[entry + 32] ^= 4
    elif scenario == "masked-before-and-after":
        n = struct.unpack_from("<Q", data, entry + 24)[0]
        cpu[n - first - 1]["payload"]["cpsr"] |= 0x80
        for offset in [48, 56]:
            data[entry + offset] |= 0x80
    elif scenario == "omitted-return":
        assert returning == len(data) - 65, "use a two-transition VBlank sample"
        del data[returning:]
        payload["rows"] -= 1
    elif scenario == "destination" or scenario == "subs-coforged-destination":
        old = struct.unpack_from("<I", data, returning + 40)[0]
        new = old ^ 4
        struct.pack_into("<I", data, returning + 40, new)
        if scenario == "subs-coforged-destination":
            successor = cpu[owner - first + 1]["payload"]
            assert successor["pc"] == old
            successor["pc"] = new
            successor["r15"] = (successor["r15"] + new - old) & 0xffffffff
    elif scenario == "return-condition-never":
        original = struct.unpack_from("<I", data, returning + 44)[0]
        opcode = original | 0xF0000000
        struct.pack_into("<I", data, returning + 44, opcode)
        cpu[owner - first]["payload"]["opcode"] = opcode
    elif scenario == "shift-cold-counters":
        for e in events:
            if e["class"] == "mesen_instruction_counter_fence":
                e["payload"]["native_count"] += 20
    elif scenario == "frame-count":
        closing = next(r for r in events[index:] if r["class"] == "gba_arm7tdmi_irq_fence")
        closing["payload"]["fetches"] -= 1
    else:
        raise AssertionError(scenario)
    payload["data"] = data.hex()
    blocks = [bytes.fromhex(r["payload"]["data"]) for r in events
              if r["frame"] == frame and r["class"] == block]
    closing = next(r for r in events[index:] if r["class"] == "gba_arm7tdmi_irq_fence")
    closing["payload"]["rows_sha256"] = digest(b"".join(blocks))


def check_quiet_seam(cli, index):
    # Change only the independent IRQ baseline; both halves must still verify alone.
    header, left, right = [json.loads(line) for line in index.read_bytes().splitlines()]
    src = (index.parent / right["bundle_path"]).resolve()
    left["bundle_path"] = str((index.parent / left["bundle_path"]).resolve())
    for ref in [left, right]:
        ok = check(cli, index.parent / ref["bundle_path"], ref["manifest_sha256"])
        assert ok.returncode == 0, ok.stderr
    with tempfile.TemporaryDirectory() as tmp:
        dst = Path(tmp) / src.name
        shutil.copytree(src, dst)
        mp = dst / "manifest.json"
        m = json.loads(mp.read_bytes())
        member, = [row for row in m["members"] if row["role"] == "events"]
        path = dst / member["path"]
        rows = [json.loads(l) for l in path.read_bytes().splitlines()]
        assert all(r["class"] != "gba_arm7tdmi_irq_block" for r in rows)
        for row in rows:
            if row["class"] == "gba_arm7tdmi_irq_fence":
                row["payload"]["count"] += 1
        data = b"".join(encode(r) + b"\n" for r in rows)
        path.write_bytes(data)
        member["sha256"] = digest(data)
        m["counters"]["bytes"] = member["bytes"] = len(data)
        mp.write_bytes(encode(m))
        right.update(bundle_path=str(dst), manifest_sha256=digest(mp.read_bytes()))
        valid = check(cli, dst, right["manifest_sha256"])
        assert valid.returncode == 0, valid.stderr
        combined = Path(tmp) / "campaign.jsonl"
        combined.write_bytes(b"".join(encode(r) + b"\n" for r in (header, left, right)))
        result = subprocess.run([cli, "verify-instruction-campaign", combined], text=True, capture_output=True)
        reason = "GBA IRQ native fence seam differs"
        assert result.returncode and reason in result.stderr, result.stderr
        return reason

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cli", type=Path)
    ap.add_argument("bundle", type=Path)
    ap.add_argument("--manifest-sha256", required=True)
    ap.add_argument("--quiet-split-index", type=Path)
    args = ap.parse_args()
    cli, src = args.cli.resolve(), args.bundle.resolve()
    verified = check(cli, src, args.manifest_sha256)
    assert verified.returncode == 0, verified.stderr
    span = json.loads(verified.stdout)["gba_irq"]
    assert span["accepted"] == span["returned"] == 1, span
    failures = {}
    cases = {"wrong-owner": "GBA IRQ owner PC/opcode or clock differs",
             "masked-before-and-after": "GBA IRQ entry vector, LR or saved status differs",
             "omitted-return": "GBA IRQ native transition or dispatch count differs",
             "destination": "GBA IRQ destination dispatch, clock or bank differs",
             "return-condition-never": "GBA IRQ return owner, status restoration or return opcode differs",
             "frame-count": "GBA IRQ native transition or dispatch count differs",
             "shift-cold-counters": "GBA IRQ open interval or invalid first launch counts"}
    manifest = json.loads((src / "manifest.json").read_bytes())
    member, = [m for m in manifest["members"] if m["role"] == "events"]
    rows = [json.loads(l) for l in (src / member["path"]).read_bytes().splitlines()]
    transition, = [bytes.fromhex(e["payload"]["data"]) for e in rows
                   if e["class"] == "gba_arm7tdmi_irq_block" and e["payload"]["rows"] == 2]
    op = struct.unpack_from("<I", transition, 65 + 44)[0]
    if op & 0x0ffff000 == 0x025ef000:
        cases["destination"] = cases["subs-coforged-destination"] = (
            "GBA IRQ SUBS destination differs from banked LR minus immediate")
    for name, reason in cases.items():
        with tempfile.TemporaryDirectory() as tmp:
            dst = Path(tmp) / src.name
            shutil.copytree(src, dst)
            manifest_path = dst / "manifest.json"
            manifest = json.loads(manifest_path.read_bytes())
            member, = [m for m in manifest["members"] if m["role"] == "events"]
            path = dst / member["path"]
            rows = [json.loads(line) for line in path.read_bytes().splitlines()]
            mutate(rows, name)
            raw = b"".join(encode(r) + b"\n" for r in rows)
            path.write_bytes(raw)
            member["sha256"] = digest(raw)
            member["bytes"] = manifest["counters"]["bytes"] = len(raw)
            serialized = encode(manifest)
            manifest_path.write_bytes(serialized)
            result = check(cli, dst, digest(serialized))
            assert result.returncode and reason in result.stderr, (name, result.stderr)
            failures[name] = reason
    if args.quiet_split_index:
        failures["quiet-campaign-seam"] = check_quiet_seam(cli, args.quiet_split_index.resolve())
    print(json.dumps({"source_manifest_sha256": args.manifest_sha256, "rejections": failures}, indent=2))


if __name__ == "__main__":
    main()
