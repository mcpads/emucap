#!/usr/bin/env python3
"""Check a real Twinkle Star Sprites interval and adversarial offline media comparisons."""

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


def lookup(cli, bundle, sha, cue, pc, success=True):
    process = subprocess.run(
        [
            cli,
            "lookup-neogeo-cd-fetch",
            bundle,
            "--manifest-sha256",
            sha,
            "--cue",
            cue,
            "--address",
            hex(pc),
        ],
        text=True,
        capture_output=True,
    )
    if success:
        assert process.returncode == 0, process.stderr
        return json.loads(process.stdout)
    assert process.returncode, process.stdout
    return process.stderr.strip()


def synthetic_controls(args, original, original_hash, selected):
    # These derivatives test reader decisions. The retained native CPU rows all came
    # from the original commercial disc. No emulator ran on the modified images.
    with tempfile.TemporaryDirectory() as temporary:
        temp = Path(temporary)
        bundle = temp / original.name
        shutil.copytree(original, bundle)
        cd = temp / "data.bin"
        cue = temp / "test.cue"
        cue.write_bytes(
            b'FILE "data.bin" BINARY\n TRACK 01 MODE1/2352\n INDEX 01 00:00:00\n'
        )
        data = bytearray(
            (args.cue.parent / selected["initial_ipl"]["track"]).read_bytes()
        )
        m = json.loads((bundle / "manifest.json").read_bytes())

        def publish():
            cd.write_bytes(data)
            g = hashlib.sha256(b"emucap-cue-graph-sha256\0")
            for name, raw in [(b"entry.cue", cue.read_bytes()), (b"data.bin", data)]:
                g.update(
                    struct.pack("<Q", len(name)) + name + struct.pack("<Q", len(raw))
                )
                g.update(raw)
            c = m["runtime"]["content"]
            c.update(
                sha256=g.hexdigest(),
                bytes=len(data) + cue.stat().st_size,
                path_hint=cue.name,
            )
            raw = json.dumps(m, indent=2).encode()
            (bundle / "manifest.json").write_bytes(raw)
            return digest(raw)

        sha = publish()
        refused = lookup(args.cli, original, original_hash, cue, selected["pc"], False)
        assert "disc graph differs" in refused
        pos = selected["byte_candidates"][0][0]["track_offset"]
        data[pos] ^= 1
        changed = lookup(args.cli, bundle, publish(), cue, selected["pc"])
        assert changed["observations"][0]["declared_bytes_equal"] is False
        # Keep the IPL file extent and size. Move another existing PRG declaration
        # across the same title PC; both files must be reported as candidates.
        old = b"COL.PRG,0,0C0000"
        new = b"COL.PRG,0,000000"
        at = selected["initial_ipl"]["ipl_lba"] * 2352 + 16
        where = data.index(old, at, at + 2048)
        data[where : where + len(old)] = new
        overlap = lookup(args.cli, bundle, publish(), cue, selected["pc"])
        assert overlap["declared_opcode"] is None and all(
            len(b) == 2 for b in overlap["byte_candidates"]
        )
        assert overlap["observations"][0]["declared_bytes_equal"] is None
        return {
            "original_graph_refusal": refused,
            "changed_prg_match": False,
            "overlapping_candidates": overlap["byte_candidates"],
        }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("cli", "bundle", "cue", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--manifest-sha256", required=True)
    a = p.parse_args()
    result = {}
    rows = []
    for member in sorted((a.bundle / "events").glob("*.ndjson")):
        for line in member.open():
            e = json.loads(line)
            if e["class"] == "neogeo_m68k_instruction":
                rows.append(
                    (
                        e["payload"]["pc"],
                        e["payload"]["opcode"],
                        e["payload"]["ordinal"],
                        e["clock"]["tick"],
                    )
                )
    for pc in (0x1054, 0x105A, 0x105C, 0, 0x1FFFFE, 0xC00000):
        r = lookup(a.cli, a.bundle, a.manifest_sha256, a.cue, pc)
        assert r["instruction_records"] == len(rows)
        observed = [row for row in rows if row[0] == pc]
        assert r["hits"] == len(observed) and r["native_last_writer_observed"] is False
        if pc in (0x1054, 0x105A, 0x105C):
            assert len(observed) == 1 and r["observations"][0]["declared_bytes_equal"]
            first = r["observations"][0]["samples"]["first"]
            assert (first["opcode"], first["ordinal"], first["tick"]) == observed[0][1:]
            image = r["initial_ipl"]
            high, low = (b[0] for b in r["byte_candidates"])
            file = image["programs"][high["program"]]
            assert file["name"] == "MAIN_PRG.PRG" and low["program"] == high["program"]
            assert (file["lba"], file["ram_start"], file["size"]) == (225, 0, 0x90000)
            assert digest((a.cue).read_bytes()) == image["cue_sha256"]
            track = a.cue.parent / image["track"]
            with track.open("rb") as f:
                assert (
                    hashlib.file_digest(f, "sha256").hexdigest()
                    == image["track_sha256"]
                )
                f.seek(high["track_offset"])
                assert (
                    int.from_bytes(f.read(2), "big")
                    == r["declared_opcode"]
                    == first["opcode"]
                )
        else:
            assert r["declared_opcode"] is None
            if pc == 0:
                assert r["switched_vectors"]
            else:
                assert r["byte_candidates"] == [[], []]
        result[hex(pc)] = r
    result["synthetic"] = synthetic_controls(
        a, a.bundle, a.manifest_sha256, result["0x1054"]
    )
    a.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
