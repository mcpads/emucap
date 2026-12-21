"""Record the serviced first M1 in GG and SMS, including changing slots and executing RAM."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from nes_cartridge_forgery import check as challenge

BLOCK = "sms_cartridge_fetch_block"
FENCE = "sms_cartridge_fetch_fence"


def guest(path, mapper, header, prefix):
    data = bytearray(0x6000 if mapper == "flat" else 5 * 0x4000)
    if mapper == "flat":
        # The 24 KiB image gets padded to 32 KiB, then mirrored. Two native
        # loader zeroes at $7ffe/$7fff fall through to the original first byte.
        data[:3] = bytes.fromhex("c3fe7f")
    else:
        data[:3] = bytes.fromhex("c30041")
        if mapper == "codemasters":
            data[0x7FE6:0x7FEA] = bytes.fromhex("0100ffff")
        prog = bytearray.fromhex("f331e0df")

        def write(addr, v):
            prog.extend(bytes((0x3E, v, 0x32)) + addr.to_bytes(2, "little"))

        def call(i):
            prog.extend(bytes.fromhex("cd00a032") + bytes((0x10 + i, 0xC0)))

        bank_reg = 0x8000 if mapper == "codemasters" else 0xFFFF
        ram_reg = 0x4000 if mapper == "codemasters" else 0xFFFC
        for i, b in enumerate((2, 3, 2)):
            write(bank_reg, b)
            data[b * 0x4000 + 0x2000 : b * 0x4000 + 0x2003] = bytes(
                (0x3E, 0x40 + b, 0xC9)
            )
            call(i)
        write(ram_reg, 0x81 if mapper == "codemasters" else 8)
        for i, v in enumerate((0x3E, 0xAB, 0xC9)):
            write(0xA000 + i, v)
        call(3)
        write(ram_reg, 1 if mapper == "codemasters" else 0)
        if prefix:
            # DD 21 nn loads IX. Its second M1 is an extension of the same
            # instruction and must not appear as another primary fetch.
            for i, v in enumerate(bytes.fromhex("dd213412c9")):
                write(0xC100 + i, v)
            prog.extend(bytes.fromhex("cd00c1"))
        prog.extend(bytes.fromhex("c30041"))
        data[0x4100 : 0x4100 + len(prog)] = prog
    path.write_bytes((bytes([0xA5]) * 512 if header else b"") + data)


def record(args, d, rom, parts, pcs, guest_ram, repeatable=True):
    d.mkdir()
    env = os.environ.copy()
    env.pop("MESEN_BIN", None)
    env.update(
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    if args.native:
        env["MESEN_BIN"] = str(args.native.resolve())
    w = Witness(d, env, args.bin / "emucap-mcp")
    rows = hashlib.sha256()
    totals = 0
    results = []
    try:
        w.process.initialize()
        session = w.launch_frozen(
            "gamegear", rom, execution_profile="repeatable" if repeatable else None
        )
        try:
            status = w.call("status")
            # Controlled launch parks before the first instruction. Advance exactly
            # one field with the existing launch-origin CPU profile to obtain a VDP fence.
            warm = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin="launch_first_instruction",
                        frames=1,
                        output_root=str(d),
                        event_classes=[
                            "frame_boundary",
                            "sms_z80_dispatch",
                            "mesen_instruction_counter_fence",
                            "frame_completed",
                        ],
                    ),
                ),
            )
            assert warm["integrity"] == "complete", warm
            for frames in parts:
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=dict(
                            origin="next_frame_boundary",
                            frames=frames,
                            output_root=str(d),
                            event_classes=[
                                "frame_boundary",
                                BLOCK,
                                FENCE,
                                "frame_completed",
                            ],
                        ),
                    ),
                )
                assert ref["integrity"] == "complete", ref
                out = Path(ref["bundle_path"])
                m = json.loads((out / "manifest.json").read_bytes())
                for f in sorted((out / "events").glob("*.ndjson")):
                    for line in f.read_bytes().splitlines():
                        e = json.loads(line)
                        if e["class"] == BLOCK:
                            rows.update(bytes.fromhex(e["payload"]["data"]))
                            totals += e["payload"]["rows"]
                            if not pcs:
                                pcs = [
                                    int.from_bytes(
                                        bytes.fromhex(e["payload"]["data"])[28:30],
                                        "little",
                                    )
                                ]
                queries = {}
                for addr in pcs:
                    cmd = [
                        args.bin / "emucap",
                        "lookup-sms-cartridge-fetch",
                        out,
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                        "--rom",
                        rom,
                        "--address",
                        hex(addr),
                    ]
                    queries[str(addr)] = json.loads(subprocess.check_output(cmd))
                results.append(
                    dict(
                        queries=queries,
                        runtime=m["runtime"],
                        manifest_sha256=ref["manifest_sha256"],
                    )
                )
                if guest_ram and len(parts) == 2 and len(results) == 1:
                    results[-1]["rejections"] = challenge(
                        args.bin / "emucap", out, rom, sms=True
                    )
            if guest_ram:
                got = w.call(
                    "read_memory",
                    dict(memory_type="smsMemory", address=0xC010, length=4),
                )["hex"].lower()
                assert got == "424342ab", got
                results[-1]["guest_ram_c010"] = got
        finally:
            w.call("stop", dict(launch_id=session["launch_id"]))
    finally:
        w.process.close()
    return dict(rows=totals, sha256=rows.hexdigest(), windows=results)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--stock", type=Path, action="append", default=[])
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    case = {}
    with tempfile.TemporaryDirectory(prefix="sms-m1-") as t:
        base = Path(t)
        for mode, mapper, header in [
            ("gg", "sega", False),
            ("sms", "codemasters", True),
            ("sms", "flat", False),
            ("sms", "sega", False),
            ("gg", "codemasters", True),
        ] + [(str(i), "stock", False) for i in range(len(a.stock))]:
            name = mode + "-" + mapper
            rom = (
                a.stock[int(mode)].resolve()
                if mapper == "stock"
                else base / (name + "." + mode)
            )
            prefix = (mode, mapper) in [("sms", "sega"), ("gg", "codemasters")]
            if mapper != "stock":
                guest(rom, mapper, header, prefix)
            pcs = (
                []
                if mapper == "stock"
                else [0x7FFE, 0x8000] if mapper == "flat" else [0xA000]
            )
            if prefix:
                pcs.extend([0xC100, 0xC101])
            split = record(
                a,
                base / (name + "-split"),
                rom,
                [1, 1],
                pcs,
                mapper in ("sega", "codemasters"),
            )
            whole = record(
                a,
                base / (name + "-whole"),
                rom,
                [2],
                pcs,
                mapper in ("sega", "codemasters"),
            )
            assert (split["rows"], split["sha256"]) == (whole["rows"], whole["sha256"])
            q = whole["windows"][0]["queries"]
            if prefix:
                assert q[str(0xC100)]["query_non_cartridge_sources"]["work_ram"] > 0
                assert q[str(0xC101)]["query_non_cartridge_fetches"] == 0
            if mapper == "flat":
                assert (
                    q[str(0x7FFE)]["query_non_cartridge_sources"]["loader_padding"] > 0
                )
                assert q[str(0x8000)]["locations"][0]["file_offset"] == 0
            elif mapper != "stock":
                r = q[str(0xA000)]
                assert [l["file_offset"] for l in r["locations"]] == [
                    (512 if header else 0) + x for x in (0xA000, 0xE000)
                ]
                assert all(l["opcode"] == 0x3E for l in r["locations"])
                assert r["query_non_cartridge_sources"]["cartridge_ram"] > 0
            case[name] = dict(split=split, whole=whole)
            if (mode, mapper) in [("gg", "sega"), ("sms", "codemasters")]:
                ordinary = record(
                    a,
                    base / (name + "-ordinary"),
                    rom,
                    [1],
                    [0xA000],
                    True,
                    repeatable=False,
                )
                assert (
                    ordinary["windows"][0]["queries"][str(0xA000)][
                        "query_non_cartridge_sources"
                    ]["cartridge_ram"]
                    > 0
                )
                case[name]["ordinary"] = ordinary
            a.output.write_text(json.dumps(case, indent=2) + "\n")


if __name__ == "__main__":
    main()
