"""Check actual 68000 BUSREQ, BUSACK and ZRESET callbacks against guest register readbacks."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import struct
import subprocess

HERE = Path(__file__).resolve().parent
LONG = runpy.run_path(str(HERE / "md-joint-long-campaign.py"))
JOINT = LONG["JOINT"]
BUS = "md_z80_bus_control"
FENCE = BUS + "_fence"


def fixture(path):
    LONG["fixture"](path)
    rom = bytearray(path.read_bytes())
    # Mirror even byte reads back BUSACK in D2. Odd byte read/write are open bus.
    extra = bytes.fromhex("1439 00a1 1102 1639 00a1 1103 13c0 00a1 1103 4e73")
    rom[0x310 : 0x310 + len(extra)] = extra
    struct.pack_into(
        ">H",
        rom,
        0x18E,
        sum(x[0] for x in struct.iter_unpack(">H", rom[0x200:])) & 65535,
    )
    path.write_bytes(rom)


def inspect(result):
    hash_ = hashlib.sha256()
    counts = [0, 0, 0]
    pending = {}
    samples = {}
    previous = None
    mirrored = 0
    for m in result["bundles"]:
        bundle = Path(m["bundle_path"])
        for part in sorted((bundle / "events").glob("*.ndjson")):
            for line in part.open():
                e = json.loads(line)
                p = e["payload"]
                if e["class"] == BUS:
                    if previous is not None:
                        assert p["ordinal"] == previous + 1
                    previous = p["ordinal"]
                    counts[p["kind"]] += 1
                    assert p["address"] != 0xA11103
                    if p["pc"] == 0x304:
                        assert (
                            p["kind"] == 1
                            and p["width"] == 2
                            and p["data"] == pending["d0"] & 65535
                        )
                        samples.setdefault("request" if p["data"] else "release", p)
                    elif p["pc"] in (0x30A, 0x310):
                        width = 2 if p["pc"] == 0x30A else 1
                        assert p["kind"] == 0 and p["width"] == width
                        assert p["address"] == (0xA11100 if width == 2 else 0xA11102)
                        pending["returned"] = p["data"]
                        samples.setdefault(
                            "read_word" if width == 2 else "read_byte", p
                        )
                        mirrored += width == 1
                    hash_.update(JOINT["compact"]([e["frame"], e["clock"]["tick"], p]))
                if e["class"] == LONG["OP"] and p["cpu_id"] == 0:
                    d0, d1, d2 = struct.unpack_from(
                        "<III", bytes.fromhex(p["state_le"]), 10
                    )
                    if p["pc"] == 0x304:
                        pending["d0"] = d0
                    if p["pc"] == 0x310:
                        assert d1 & 65535 == pending.pop("returned")
                    if p["pc"] == 0x316:
                        assert d2 & 255 == pending.pop("returned")
    assert min(counts) > 0 and mirrored
    return dict(
        rows=counts,
        sha256=hash_.hexdigest(),
        mirrored_readbacks=mirrored,
        examples=samples,
    )


def run(a):
    a.output.mkdir()
    cart = a.output / "bus.md"
    fixture(cart)
    results = []
    for name, size in (("split", a.window), ("whole", 2 * a.window)):
        result = JOINT["session"](
            a,
            a.output / name,
            cart,
            0,
            "joint",
            [size] * (a.frames // size),
            extra_classes=(BUS, FENCE),
        )
        results.append(inspect(result))
    assert results[0] == results[1] and results[0]["mirrored_readbacks"] == a.frames - 1
    cli = a.bin / "emucap"
    cmp = json.loads(
        subprocess.check_output(
            [
                cli,
                "compare-instruction-campaigns",
                a.output / "split/campaign.jsonl",
                a.output / "whole/campaign.jsonl",
            ]
        )
    )
    for key in ("first", "second"):
        trace = cmp[key]["md_scheduler"]
        assert trace["end"]["bus_callbacks"] - trace["start"]["bus_callbacks"] == sum(
            results[0]["rows"]
        )
    negative = forge(cli, Path(result["bundles"][0]["bundle_path"]), a.output)
    proof = dict(
        rom=hashlib.sha256(cart.read_bytes()).hexdigest(),
        native=result["host_build"],
        comparison=cmp,
        observed=results[0],
        rejected=negative,
    )
    (a.output / "proof.json").write_text(json.dumps(proof, indent=2) + "\n")
    if not a.keep:
        for name in ("split", "whole"):
            shutil.rmtree(a.output / name)


def forge(cli, source, folder):
    result = {}
    for label, field, match, reason in [
        ("forged_owner", "owner_ordinal", lambda c, p: c == BUS, "active 68000"),
        (
            "missing_callback",
            "ordinal",
            lambda c, p: c == BUS and p["ordinal"] > 0,
            "missing or misplaced",
        ),
        (
            "forged_device_count",
            "ordinal",
            lambda c, p: c == FENCE and p["closing"],
            "count/state",
        ),
        (
            "forged_return_open_bus",
            "data",
            lambda c, p: c == BUS and p["kind"] == 0 and p["data"] >= 16,
            "digest mismatch",
        ),
    ]:
        parent = folder / label
        bundle = parent / source.name
        shutil.copytree(source, bundle)
        try:
            mp = bundle / "manifest.json"
            manifest = json.loads(mp.read_bytes())
            member = next(m for m in manifest["members"] if m["role"] == "events")
            path = bundle / member["path"]
            rows = path.read_bytes().splitlines(keepends=True)
            for idx, line in enumerate(rows):
                event = json.loads(line)
                p = event["payload"]
                if match(event["class"], p):
                    if label == "missing_callback":
                        del rows[idx]
                        for at in range(idx, len(rows)):
                            row = json.loads(rows[at])
                            row["sequence"] = at
                            rows[at] = JOINT["compact"](row)
                        break
                    v = p[field]
                    p[field] = v ^ (2 if field == "data" else 1)
                    changed = JOINT["compact"](event)
                    if len(changed) != len(line):
                        continue
                    rows[idx] = changed
                    break
            else:
                raise AssertionError(label)
            path.write_bytes(b"".join(rows))
            manifest["counters"]["events"] = member["records"] = len(rows)
            manifest["counters"]["bytes"] = member["bytes"] = path.stat().st_size
            member["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            mp.write_text(json.dumps(manifest, separators=(",", ":")))
            check = subprocess.run(
                [
                    cli,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    hashlib.sha256(mp.read_bytes()).hexdigest(),
                ],
                capture_output=True,
                text=True,
            )
            assert check.returncode and reason in check.stderr, (label, check.stderr)
            result[label] = check.stderr.strip()
        finally:
            shutil.rmtree(parent)
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("output", "bin"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--repo", type=Path, default=JOINT["ROOT"])
    p.add_argument("--binary", type=Path)
    p.add_argument("--frames", type=int, default=120)
    p.add_argument("--window", type=int, default=15)
    p.add_argument("--keep", action="store_true")
    a = p.parse_args()
    if a.window < 1 or a.frames < 4 * a.window or a.frames % (2 * a.window):
        p.error("choose an even number of at least four windows")
    run(a)
