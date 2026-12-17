"""Check serviced HuCard opcode byte ownership across mirrors, mapper, RAM and header boundaries."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

CPU = "pce_hucard_instruction"
FENCE = CPU + "_fence"


def cartridge(name, path):
    size = {
        "mirror384": 0x60000,
        "header512": 0x80000,
        "sf2": 0x280000,
        "populous": 0x10000,
        "mcgenjin": 0x80000,
        "padding": 0x12001,
    }[name]
    rom = bytearray(size)
    code = bytearray.fromhex("78 a9f8 5302 a2ff 9a")
    call = lambda bank: bytes((0xA9, bank, 0x53, 4, 0x20, 0, 0x41))
    writes = lambda addr, value: bytes((0xA9, value, 0x8D, addr & 255, addr >> 8))
    header = bytes([0x55]) * 512 if name == "header512" else b""

    def sub(offset, op):
        rom[offset : offset + 2] = bytes([op, 0x60])

    if name in ("mirror384", "header512"):
        for bank, source, op in (
            [(0, 0, 0xE8), (0x20, 0, 0xE8), (0x40, 32, 0xC8), (0x50, 32, 0xC8)]
            if name == "mirror384"
            else [(0, 0, 0xE8), (0x20, 32, 0xC8), (0x40, 32, 0xC8), (0x50, 48, 0x88)]
        ):
            sub(source * 8192 + 0x100, op)
            code += call(bank)
    elif name == "sf2":
        for latch in (0, 1, 3):
            sub(0x80000 + latch * 0x80000 + 0x100, [0xE8, 0xC8, 0, 0x88][latch])
            code += writes(0xFFF0 + latch, 0) + call(0x40)
        rom[0x200200:0x200202] = bytes.fromhex("80fe")
        code += bytes.fromhex("4c0042")
    elif name == "populous":
        rom[0x1F26:0x1F2E] = b"POPULOUS"
        code += (
            bytes.fromhex("a940 5304")
            + writes(0x4100, 0xE8)
            + writes(0x4101, 0x60)
            + call(0x40)
        )
    elif name == "padding":
        # A short final bank contains a copied byte at offset 0; subsequent FF is filled by the loader as opcode FF (BBS7).
        code += bytes.fromhex("a909 5304 4c0041")
    else:
        rom[0x1FD0:0x1FDD] = b"MCGENJIN" + bytes((0x80, 2, 0, 0x10, 0))
        sub(0x100, 0xE8)
        sub(0x40100, 0xC8)
        code += call(0)
        code += bytes.fromhex("a920 5304") + writes(0x400F, 1) + call(0x20)
        # Execute the mode writes from WRAM, which is unaffected by reversed cartridge data lines.
        # Reverse encodings of INY/RTS in a distinct location on the selected second ROM bank.
        rom[0x40200:0x40202] = bytes([0x13, 0x06])
        ram = (
            writes(0x400E, 1)
            + bytes.fromhex("200042")
            + writes(0x400E, 0)
            + bytes.fromhex("60")
        )
        for i, v in enumerate(ram):
            code += writes(0x2300 + i, v)
        code += (
            bytes.fromhex("200023 a940 5304")
            + writes(0x4100, 0xE8)
            + writes(0x4101, 0x60)
            + call(0x40)
        )
    code += bytes.fromhex("80fe")
    rom[0x180] = 0xE8  # same byte at a distinct offset for the forgery check
    rom[: len(code)] = code
    rom[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(header + rom)


def run(args, name, expected):
    rom = args.output / (name + ".pce")
    cartridge(name, rom)
    folder = args.output / name
    folder.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="pce",
                content_path=str(rom),
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        verify_launch(launch, args.binary)
        status = w.call("status")
        classes = ["frame_boundary", CPU, FENCE, "frame_completed"]
        assert set(classes) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }

        def record(origin, frames=1):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=frames,
                        event_classes=classes,
                        output_root=str(folder),
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            path = Path(ref["bundle_path"])
            verify_bundle_host(path, launch)
            return ref, path

        res, bundle = record("reset_release")

        def lookup(pc):
            return json.loads(
                subprocess.check_output(
                    [
                        args.bin / "emucap",
                        "lookup-pce-hucard-fetch",
                        bundle,
                        "--manifest-sha256",
                        res["manifest_sha256"],
                        "--rom",
                        rom,
                        "--address",
                        hex(pc),
                    ]
                )
            )

        row = lookup(0x4100)
        found = [
            (p["physical"], p["file_offset"], p["opcode"]) for p in row["locations"]
        ]
        assert sorted(found) == sorted(expected), (name, found, expected)
        if name in ("padding", "populous", "mcgenjin"):
            assert row["pc_fetches_without_primary_source"] > 0, (name, row)
        if name == "mcgenjin":
            reverse = lookup(0x4200)
            assert [
                (r["source_kind"], r["raw_byte"], r["opcode"], r["file_offset"])
                for r in reverse["locations"]
            ] == [(2, 0x13, 0xC8, 0x40200)]
        assert row["verified_cartridge_fetches"] > 0
        if name == "mirror384":
            reject_alias(args, rom, bundle)
        if name == "sf2":
            save = folder / "latched.state"
            w.call("save_state", dict(path=str(save)))
            intervals = []
            for trial in range(2):
                if trial:
                    w.call("load_state", dict(path=str(save)))
                res, bundle = record("next_frame_boundary")
                image = lookup(0x4200)
                sites = image["locations"]
                assert len(sites) == 1 and sites[0]["file_offset"] == 0x200200
                assert sites[0]["occurrences"] == image["instruction_records"]
                trace = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-instruction-trace",
                            bundle,
                            "--manifest-sha256",
                            res["manifest_sha256"],
                        ]
                    )
                )
                intervals.append(
                    (trace["producer_coverage"]["clock_epoch"], sites[0]["occurrences"])
                )
            assert (
                intervals[0][0] != intervals[1][0]
                and intervals[0][1] == intervals[1][1]
            )
            (folder / "restore.json").write_text(json.dumps(intervals))
            split = [
                bundle
            ]  # First verified single-frame window following the restore.
            res, bundle = record("next_frame_boundary")
            assert lookup(0x4200)["locations"][0]["file_offset"] == 0x200200
            split.append(bundle)
            w.call("load_state", dict(path=str(save)))
            res, whole = record("next_frame_boundary", 2)
            bundle = whole
            full = lookup(0x4200)

            def sequence(paths):
                start_tick = start_ordinal = None
                rows = 0
                digest = hashlib.sha256()
                fences = []
                for part in paths:
                    for f in sorted((part / "events").glob("*.ndjson")):
                        for line in f.open():
                            e = json.loads(line)
                            p = e["payload"]
                            if e["class"] == FENCE:
                                fences.append(
                                    [
                                        p["ordinal"],
                                        e["clock"]["tick"],
                                        p["fetch_rows"],
                                        p["native_fetch_sha256"],
                                    ]
                                )
                            if e["class"] != CPU:
                                continue
                            if start_tick is None:
                                start_tick = e["clock"]["tick"]
                                start_ordinal = p["ordinal"]
                            tick = e["clock"]["tick"] - start_tick
                            assert p.pop("ordinal") - start_ordinal == rows
                            p.pop("epoch")
                            digest.update(
                                json.dumps(
                                    [tick, p], sort_keys=True, separators=(",", ":")
                                ).encode()
                                + b"\n"
                            )
                            rows += 1
                return dict(rows=rows, digest=digest.hexdigest(), fences=fences)

            first, second = sequence(split), sequence([whole])
            assert first["rows"] == second["rows"] == full["verified_cartridge_fetches"]
            assert first["digest"] == second["digest"]
            assert first["fences"][1][:2] == first["fences"][2][:2]
            assert (
                second["fences"][-1][2] == first["fences"][1][2] + first["fences"][3][2]
            )
            (folder / "partitions.json").write_text(
                json.dumps(dict(split=first, whole=second), indent=2) + "\n"
            )

        (folder / "result.json").write_text(json.dumps(row, indent=2) + "\n")
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def reject_alias(args, rom, source):
    wrong = args.output / "different-media.pce"
    altered = bytearray(rom.read_bytes())
    altered[-1] ^= 1
    wrong.write_bytes(altered)
    result = subprocess.run(
        [
            args.bin / "emucap",
            "lookup-pce-hucard-fetch",
            source,
            "--manifest-sha256",
            hashlib.sha256((source / "manifest.json").read_bytes()).hexdigest(),
            "--rom",
            wrong,
            "--address",
            "0x4100",
        ],
        capture_output=True,
        text=True,
    )
    assert (
        result.returncode
        and "raw HuCard differs from managed primary input" in result.stderr
    ), result.stderr
    bundle = args.output / "same-byte-remap" / source.name
    shutil.copytree(source, bundle)
    m = json.loads((bundle / "manifest.json").read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    file = bundle / member["path"]
    rows = [json.loads(l) for l in file.read_bytes().splitlines()]
    r = next(
        r["payload"] for r in rows if r["class"] == CPU and r["payload"]["pc"] == 0x4100
    )
    data = rom.read_bytes()
    off = 0x180
    assert data[off] == r["raw_byte"]
    assert off != r["file_offset"]
    r["file_offset"] = off
    encoded = b"".join(
        json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
    )
    file.write_bytes(encoded)
    member.update(sha256=hashlib.sha256(encoded).hexdigest(), bytes=len(encoded))
    raw = json.dumps(m, separators=(",", ":")).encode()
    (bundle / "manifest.json").write_bytes(raw)
    result = subprocess.run(
        [
            args.bin / "emucap",
            "lookup-pce-hucard-fetch",
            bundle,
            "--manifest-sha256",
            hashlib.sha256(raw).hexdigest(),
            "--rom",
            rom,
            "--address",
            "0x4100",
        ],
        capture_output=True,
        text=True,
    )
    assert (
        result.returncode
        and "native HuCard fetch count or digest differs" in result.stderr
    ), result.stderr


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    cases = {
        "mirror384": [
            (0x100, 0x100, 0xE8),
            (0x40100, 0x100, 0xE8),
            (0x80100, 0x40100, 0xC8),
            (0xA0100, 0x40100, 0xC8),
        ],
        "header512": [
            (0x100, 0x300, 0xE8),
            (0x40100, 0x40300, 0xC8),
            (0x80100, 0x40300, 0xC8),
            (0xA0100, 0x60300, 0x88),
        ],
        "sf2": [
            (0x80100, 0x80100, 0xE8),
            (0x80100, 0x100100, 0xC8),
            (0x80100, 0x200100, 0x88),
        ],
        "populous": [],
        "mcgenjin": [(0x100, 0x100, 0xE8), (0x40100, 0x40100, 0xC8)],
        "padding": [],
    }
    for name, expected in cases.items():
        run(args, name, expected)
