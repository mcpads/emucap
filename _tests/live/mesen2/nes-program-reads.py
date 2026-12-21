"""Verify actual RP2A03 instruction bytes, including JSR's split operand bus cycles."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import tempfile

helpers = runpy.run_path(str(Path(__file__).with_name("nes-typed-decode.py")))["native"]
ROOT = helpers["ROOT"]
CLASSES = [
    "frame_boundary",
    "nes_program_read_block",
    "nes_program_read_fence",
    "frame_completed",
]
ROW = struct.Struct("<QQQQIHBB")


def program(rom, ux):
    helpers["fixture"](rom, ux)
    raw = bytearray(rom.read_bytes())
    base = 528 if ux else 16
    for bank in range(3 if ux else 1):
        off = base + bank * 0x4000
        raw[off : off + 9] = bytes(
            [0xA9, 0x41 + bank, 0xD0, 2, 0xEA, 0xEA, 0xF0, 2, 0x60]
        )
    rom.write_bytes(raw)


def capture(a, d, rom, seam=False):
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo.resolve()),
        EMUCAP_PORT=str(helpers["free_port"]()),
        EMUCAP_EMU_HOME=str(d / "home"),
    )
    env.pop("MESEN_BIN", None)
    if a.native:
        env["MESEN_BIN"] = str(a.native.resolve())
    w = helpers["Witness"](d, env, a.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("nes", rom)
        st = w.call("status")
        assert set(CLASSES) <= {
            e["id"] for e in st["recording_capability"]["event_classes"]
        }, st

        def record(origin):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=1,
                        event_classes=CLASSES,
                        output_root=str(d),
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            return ref

        ref = record("reset_release")
        if seam == "reference":
            return record("next_frame_boundary")
        if seam:
            following = record("next_frame_boundary")

            def stream(ref):
                for e in helpers["event_stream"](Path(ref["bundle_path"])):
                    if e["class"] == CLASSES[1]:
                        yield from ROW.iter_unpack(bytes.fromhex(e["payload"]["data"]))

            first = list(stream(ref))
            it = stream(following)
            low, high, successor = (next(it) for _ in range(3))
            prior = first[-1]
            assert (
                prior[6:] == (0x4C, 1) and low[7] == high[7] == 3 and successor[7] == 1
            )
            assert prior[3] == low[3] == high[3] == successor[3] - 1
            assert prior[0] + 1 == low[0] == high[0] - 1 == successor[0] - 2
            assert prior[5] + 1 == low[5] == high[5] - 1
            cli = a.bin / "emucap"
            partial = check(
                cli,
                ref["bundle_path"],
                rom,
                ref["manifest_sha256"],
                prior[3],
                "incomplete serviced RP2A03 encoding",
            )
            orphan = check(
                cli,
                following["bundle_path"],
                rom,
                following["manifest_sha256"],
                prior[3],
                "outside NES cartridge window",
            )
            next_whole = check(
                cli,
                following["bundle_path"],
                rom,
                following["manifest_sha256"],
                successor[3],
            )
            assert next_whole["encoding"] == [0x4C, low[6], high[6]]
            base = (cli, ref["bundle_path"], rom, ref["manifest_sha256"], prior[3])
            joined = check(*base, finish=following)
            assert joined["encoding"] == [prior[6], low[6], high[6]]
            assert joined["observed_next_opcode_fetch"]["pc"] == successor[5]
            assert joined["static_control"]["direct_target_pc"] == successor[5]
            assert joined["continuation"]["leading_operand_reads"] == 2
            skipped = record("next_frame_boundary")
            w.call("stop", dict(launch_id=launch["launch_id"]))
            launch = None
            separate = d / "independent"
            separate.mkdir()
            independent = capture(a, separate, rom, seam="reference")
            refusals = {
                name: check(
                    *base, error="does not share the native NES field seam", finish=bad
                )
                for name, bad in (
                    ("independent", independent),
                    ("nonadjacent", skipped),
                    ("self", ref),
                )
            }
            with tempfile.TemporaryDirectory() as td:
                changed = shift_counts(following, Path(td))
                check(
                    cli,
                    changed["bundle_path"],
                    rom,
                    changed["manifest_sha256"],
                    successor[3] + 1,
                )
                refusals["shifted_opcode_count"] = check(
                    *base,
                    error="does not share the native NES field seam",
                    finish=changed,
                )
            refusals["already_complete"] = check(
                cli,
                ref["bundle_path"],
                rom,
                ref["manifest_sha256"],
                first[0][3],
                error="requires an incomplete final RP2A03 opcode",
                finish=following,
            )
            ref["seam_control"] = {
                "joined": joined,
                "seam_refusals": refusals,
                "primary_tail": prior,
                "leading": [low, high],
                "first_complete": next_whole,
                "primary_refusal": partial,
                "continuation_refusal": orphan,
            }
        return ref
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def check(cli, path, rom, sha, ordinal, error=None, finish=None):
    p = subprocess.run(
        [
            cli,
            "verify-nes-cartridge-decode",
            path,
            "--manifest-sha256",
            sha,
            "--rom",
            rom,
            "--ordinal",
            str(ordinal),
            *(
                [
                    "--finish-with",
                    finish["bundle_path"],
                    "--finish-manifest-sha256",
                    finish["manifest_sha256"],
                ]
                if finish
                else []
            ),
        ],
        capture_output=True,
        text=True,
    )
    if error:
        assert p.returncode and error in p.stderr, p.stderr
        return p.stderr.strip()
    assert not p.returncode, p.stderr
    return json.loads(p.stdout)


def shift_counts(ref, root):
    src = Path(ref["bundle_path"])
    dst = root / src.name
    shutil.copytree(src, dst)
    p = dst / "manifest.json"
    m = json.loads(p.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    stream = dst / member["path"]
    events = list(map(json.loads, stream.read_bytes().splitlines()))
    seal = hashlib.sha256()
    for e in events:
        v = e["payload"]
        if e["class"] == CLASSES[1]:
            data = bytearray.fromhex(v["data"])
            for pos in range(0, len(data), ROW.size):
                owner = struct.unpack_from("<Q", data, pos + 24)[0]
                struct.pack_into("<Q", data, pos + 24, owner + 1)
            seal.update(data)
            v["data"] = data.hex()
        elif e["class"] == CLASSES[2]:
            v["opcodes"] += 1
            if v["closing"]:
                v["rows_sha256"] = seal.hexdigest()
    data = b"".join(
        json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
    )
    stream.write_bytes(data)
    member["bytes"] = m["counters"]["bytes"] = len(data)
    member["sha256"] = hashlib.sha256(data).hexdigest()
    data = json.dumps(m, separators=(",", ":")).encode()
    p.write_bytes(data)
    return {
        "bundle_path": str(dst),
        "manifest_sha256": hashlib.sha256(data).hexdigest(),
    }


def forge(cli, path, rom, ordinal, mode):
    with tempfile.TemporaryDirectory() as tmp:
        dst = Path(tmp) / path.name
        shutil.copytree(path, dst)
        manifest = dst / "manifest.json"
        m = json.loads(manifest.read_bytes())
        member = next(x for x in m["members"] if x["role"] == "events")
        stream = dst / member["path"]
        events = list(map(json.loads, stream.read_bytes().splitlines()))
        changed = False
        seal = hashlib.sha256()
        for e in events:
            p = e["payload"]
            if e["class"] == CLASSES[1]:
                raw = bytearray.fromhex(p["data"])
                for pos in range(0, len(raw), ROW.size):
                    bus, _, _, owner, off, addr, val, flags = ROW.unpack_from(raw, pos)
                    if owner == ordinal and flags == 3 and not changed:
                        if mode == "wrong_owner":
                            struct.pack_into("<Q", raw, pos + 24, owner + 1)
                        elif mode == "wrong_address":
                            assert rom.read_bytes()[528 + off + 4] == val
                            struct.pack_into("<IH", raw, pos + 32, off + 4, addr + 4)
                        else:
                            # Use a real duplicated byte at a different legal UxROM bank.
                            other = off + 0x4000
                            assert rom.read_bytes()[528 + other] == val
                            struct.pack_into("<I", raw, pos + 32, other)
                        changed = True
                p["data"] = raw.hex()
                seal.update(raw)
            elif e["class"] == CLASSES[2] and p["closing"] and mode != "wrong_bank":
                p["rows_sha256"] = seal.hexdigest()
        assert changed
        raw = b"".join(
            json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
        )
        stream.write_bytes(raw)
        member["sha256"] = hashlib.sha256(raw).hexdigest()
        member["bytes"] = m["counters"]["bytes"] = len(raw)
        raw = json.dumps(m, separators=(",", ":")).encode()
        manifest.write_bytes(raw)
        return check(
            cli,
            dst,
            rom,
            hashlib.sha256(raw).hexdigest(),
            ordinal,
            {
                "wrong_owner": "opcode owner or flags differ",
                "wrong_bank": "native opcode row digest differs",
                "wrong_address": "operand differs from its owner's instruction address",
            }[mode],
        )


def verify(args, rom, ref, which):
    path = Path(ref["bundle_path"])
    events = list(helpers["event_stream"](path))
    rows = [
        r
        for e in events
        if e["class"] == CLASSES[1]
        for r in ROW.iter_unpack(bytes.fromhex(e["payload"]["data"]))
    ]
    opcodes = [r for r in rows if r[-1] < 2]

    def fetch(r):
        return check(args.bin / "emucap", path, rom, ref["manifest_sha256"], r[3])

    seal = [e["payload"] for e in events if e["class"] == CLASSES[2]]
    assert seal[1]["count"] - seal[0]["count"] == len(rows) and seal[1][
        "opcodes"
    ] - seal[0]["opcodes"] == len(opcodes)
    result = dict(
        runtime=json.loads((path / "manifest.json").read_bytes())["runtime"],
        reads=len(rows),
        opcodes=len(opcodes),
        samples=[],
    )
    if "seam_control" in ref:
        result["seam_control"] = ref["seam_control"]
    if which == "firmware":
        seq = next(
            i for i, r in enumerate(opcodes[:-1]) if r[6] in (0x20, 0x4C, 0xD0, 0xF0)
        )
        s = fetch(opcodes[seq])
        assert (
            s["encoding"]
            and s["serviced_operands"]
            and s["observed_next_opcode_fetch"]["pc"] == opcodes[seq + 1][5]
        )
        assert opcodes[seq + 1][5] in (
            s["static_control"]["direct_target_pc"],
            s["static_control"]["fallthrough_pc"],
        )
        result["samples"].append(s)
        return result
    jsr = next(r for r in opcodes if r[6] == 0x20 and r[5] != 0xC106)
    sample = fetch(jsr)
    assert sample["encoding"] == [0x20, 0, 0x80]
    assert (
        sample["static_control"]["direct_target_pc"]
        == sample["observed_next_opcode_fetch"]["pc"]
        == 0x8000
    )
    lo, hi = sample["serviced_operands"]
    assert hi["tick"] - lo["tick"] >= 3 and lo["ordinal"] == hi["ordinal"] == jsr[3]
    assert sample["static_control"]["return_site_pc"] == jsr[5] + 3
    result["samples"].append(sample)
    seen = set()
    for r in opcodes:
        if r[5] != 0x8000 or r[4] in seen:
            continue
        seen.add(r[4])
        s = fetch(r)
        bank = r[4] // 0x4000
        assert s["encoding"] == [0xA9, 0x41 + bank]
        assert (
            s["serviced_operands"][0]["file_offset"]
            == (528 if which == "uxrom" else 16) + r[4] + 1
        )
        result["samples"].append(s)
    assert len(seen) == (3 if which == "uxrom" else 1)
    branch = next(r for r in opcodes if r[5] == 0x8002)
    s = fetch(branch)
    assert s["encoding"] == [0xD0, 2]
    assert (
        s["observed_next_opcode_fetch"]["pc"]
        == s["static_control"]["direct_target_pc"]
        == 0x8006
    )
    result["samples"].append(s)
    not_taken = fetch(next(r for r in opcodes if r[5] == 0x8006))
    assert not_taken["encoding"] == [0xF0, 2]
    assert (
        not_taken["observed_next_opcode_fetch"]["pc"]
        == not_taken["static_control"]["fallthrough_pc"]
        == 0x8008
    )
    assert not_taken["static_control"]["direct_target_pc"] == 0x800A
    result["samples"].append(not_taken)
    if which == "uxrom":
        result["rejections"] = {
            k: forge(args.bin / "emucap", path, rom, branch[3], k)
            for k in ("wrong_owner", "wrong_address", "wrong_bank")
        }
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--firmware", type=Path)
    a = p.parse_args()
    results = {}
    with tempfile.TemporaryDirectory(prefix="nes-program-reads-") as td:
        for label in ("nrom", "uxrom", *(["firmware"] if a.firmware else [])):
            d = Path(td) / label
            d.mkdir()
            rom = a.firmware if label == "firmware" else d / "probe.nes"
            if label != "firmware":
                program(rom, label == "uxrom")
            results[label] = verify(
                a, rom, capture(a, d, rom, seam=label == "uxrom"), label
            )
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
