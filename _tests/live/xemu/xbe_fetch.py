#!/usr/bin/env python3
"""Cross-check the public XBE lookup against the retail dispatch witness and decoder."""

import argparse
import json
import struct
import subprocess
import sys
from pathlib import Path
from title_dispatch import decoded_rows, default_xbe, executable_sections


def sites(bundle, mapped):
    """Collect one of each available case from actual instruction-start rows."""
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    found = {}
    for member in manifest["members"]:
        if member["role"] != "events":
            continue
        with (bundle / member["path"]).open("rb") as lines:
            for line in lines:
                event = json.loads(line)
                if event["class"] != "xbox_x86_instruction_block":
                    continue
                for ordinal, tick, cells in decoded_rows(event, 145):
                    pc, eip, phys, last, width = struct.unpack_from("<IIQQI", cells)
                    cross = (pc & 4095) + width > 4096
                    if cross and "page_crossing" not in found:
                        case = "page_crossing"
                    elif "outside_executable_sections" not in found and not any(
                        va <= pc < va + length for va, length, _ in mapped
                    ):
                        case = "outside_executable_sections"
                    else:
                        continue
                    found[case] = dict(
                        pc=pc,
                        eip=eip,
                        ordinal=ordinal,
                        tick=tick,
                        physical_first=phys,
                        physical_last=last,
                        opcode_hex=cells[28 : 28 + width].hex(),
                    )
                    if len(found) == 2:
                        return found
    return found


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bundle", "content", "cli", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--manifest-sha256", required=True)
    a = p.parse_args()
    ref = json.loads(
        subprocess.check_output(
            [
                sys.executable,
                Path(__file__).with_name("title_dispatch.py"),
                "--bundle",
                a.bundle,
                "--content",
                a.content,
                "--cli",
                a.cli,
                "--manifest-sha256",
                a.manifest_sha256,
            ]
        )
    )

    def lookup(pc):
        return json.loads(
            subprocess.check_output(
                [
                    a.cli,
                    "lookup-xbox-xbe-fetch",
                    a.bundle,
                    "--manifest-sha256",
                    a.manifest_sha256,
                    "--disc",
                    a.content,
                    "--address",
                    hex(pc),
                ]
            )
        )

    first = ref["rows"][0]
    product = lookup(first["pc"])
    assert (
        product["xbe_sha256"] == ref["xbe_sha256"]
        and product["disc_sha256"] == ref["disc_sha256"]
    )
    assert product["native_last_writer_observed"] is False
    assert [
        b[0]["xbe_offset"]
        for b in product["byte_candidates"][: len(bytes.fromhex(first["opcode"]))]
    ] == list(
        range(
            first["file_offset"],
            first["file_offset"] + len(bytes.fromhex(first["opcode"])),
        )
    )
    assert any(
        o["nominal_bytes_equal"]
        and o["first"]["opcode_hex"] == first["opcode"]
        and o["first"]["ordinal"] <= first["ordinal"] <= o["last"]["ordinal"]
        for o in product["observations"]
    )
    with a.content.open("rb") as d:
        mapped = executable_sections(d, *default_xbe(d))
    sampled = sites(a.bundle, mapped)
    results = {"title": product}
    for case, s in sampled.items():
        r = lookup(s["pc"])
        g = next(
            g
            for g in r["observations"]
            if g["width"] == len(bytes.fromhex(s["opcode_hex"]))
            and g["first"]["ordinal"] <= s["ordinal"] <= g["last"]["ordinal"]
        )
        assert case != "page_crossing" or g["crosses_linear_page"]
        if g["first"]["ordinal"] == s["ordinal"]:
            assert all(
                g["first"][k] == s[k]
                for k in (
                    "tick",
                    "eip",
                    "physical_first",
                    "physical_last",
                    "opcode_hex",
                )
            )
        results[case] = {"independent_row": s, "lookup": r}
    a.output.write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
