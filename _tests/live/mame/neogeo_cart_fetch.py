#!/usr/bin/env python3
"""Verify fixed cartridge PCs and unsupported areas using a managed capture's ROM table."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import zipfile


def run(cli, data, cart, output):
    ref = json.loads((data / "campaign.jsonl").read_text().splitlines()[1])
    folder = Path(ref["bundle_path"])
    for line in (data / "requests.jsonl").open():
        call = json.loads(line)
        if call["tool"] == "get_rom_info":
            info = call["response"]["result"]["structuredContent"]
            break
    else:
        raise AssertionError("managed launch did not return its native ROM table")

    with zipfile.ZipFile(cart) as f:
        original = f.read("093-p1.p1")
    words = []
    for events in sorted((folder / "events").glob("*.ndjson")):
        for line in events.open():
            e = json.loads(line)
            if e["class"] != "neogeo_m68k_instruction":
                continue
            p = e["payload"]
            if 0x80 <= p["pc"] < 0x100000:
                expected = int.from_bytes(original[p["pc"] : p["pc"] + 2], "little")
                assert expected == p["opcode"]
                words.append((p["pc"], expected))
    assert words, "capture did not execute the cartridge"
    output.mkdir(exist_ok=False)
    table = output / "rom-info.json"
    table.write_text(json.dumps(info))

    def lookup(pc, path=table, media=cart, ok=True):
        r = subprocess.run(
            [
                cli,
                "lookup-neogeo-cart-fetch",
                folder,
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--rom-info",
                path,
                "--cart",
                media,
                "--address",
                hex(pc),
            ],
            capture_output=True,
            text=True,
        )
        if not ok:
            assert r.returncode, r.stdout
            return r.stderr.strip()
        assert r.returncode == 0, r.stderr
        return json.loads(r.stdout)

    pc, op = words[0]
    r = lookup(pc)
    assert r["hits"] == sum(a == pc for a, _ in words)
    assert r["initial_program"]["high_byte_member_offset"] == pc + 1
    assert r["initial_program"]["low_byte_member_offset"] == pc
    assert r["initial_program"]["file_opcode"] == op
    assert [g["file_opcode_equal"] for g in r["observations"]] == [True]
    edges = {}
    for address, kind in [
        (0x7E, "switched_vectors"),
        (0x80, "slot1_fixed_program"),
        (0xFFFFE, "slot1_fixed_program"),
        (0x100000, "outside_fixed_program"),
        (0x200000, "banked_cartridge"),
        (0xC00000, "outside_fixed_program"),
    ]:
        point = lookup(address)["initial_program"]
        assert point["classification"] == kind
        if kind != "slot1_fixed_program":
            assert point["file_opcode"] is None
        edges[hex(address)] = point
    with tempfile.TemporaryDirectory() as scratch:
        altered = Path(scratch) / "wrong.json"
        info["loaded_rom_regions"]["system_bios"] ^= 1
        altered.write_text(json.dumps(info))
        refusals = [
            lookup(pc, path=altered, ok=False),
            lookup(pc, media=altered, ok=False),
            lookup(0x81, ok=False),
        ]
    (output / "result.json").write_text(
        json.dumps(
            dict(selected=r, all_fixed_hits=len(words), edges=edges, refusals=refusals),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "capture", "cart", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    a = p.parse_args()
    run(a.cli, a.capture, a.cart, a.output)
