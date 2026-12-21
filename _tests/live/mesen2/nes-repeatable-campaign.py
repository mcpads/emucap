"""Compare two independent NTSC starts, CPU dispatches and physical pad latches."""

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
from support import default_binary

fixture = importlib.import_module("portable-input-guests").fixture
index = importlib.import_module("snes-poll-campaign").write_index
CPU = "nes_rp2a03_dispatch"
CLASSES = [
    "frame_boundary",
    CPU,
    "mesen_instruction_counter_fence",
    "nes_controller_latch_with_cpu",
    "nes_controller_latch_fence",
    "frame_completed",
]


def cartridge(path, system):
    fixture("nes", path, None)
    raw = path.read_bytes()
    if system == "uxrom":
        # Bank 3 runs the reset stub while the mapper switches ROM at $8000.
        prg = bytearray(0x10000)
        prg[:0x4000] = raw[16 : 16 + 0x4000]
        prg[-0x4000 : -0x4000 + 13] = bytes.fromhex("a9028d0080a9008d00804c0080")
        prg[-6:] = bytes.fromhex("008100c00081")
        path.write_bytes(bytes.fromhex("4e45531a040021082000000700000001") + prg)


def cli(args, *words):
    return json.loads(subprocess.check_output([args.bin / "emucap", *words]))


def run(args, out):
    rom = out / "guest.nes"
    if args.rom:
        rom = args.rom.resolve()
    else:
        cartridge(rom, args.system)
    raw = rom.read_bytes()
    digest = hashlib.sha256(
        (args.repo / "adapters/mesen2/nes-repeatable-profile.json").read_bytes()
    ).hexdigest()
    results = []
    indices = []
    for case, parts in (("split", [1, 1]), ("whole", [2])):
        folder = out / case
        folder.mkdir()
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(args.repo),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(folder / "home"),
        )
        env.pop("MESEN_BIN", None)
        if args.native:
            env["MESEN_BIN"] = str(args.native.resolve())
        w = Witness(folder, env, args.bin / "emucap-mcp")
        handle = None
        try:
            w.process.initialize()
            handle = w.launch_frozen("nes", rom, execution_profile="repeatable")
            status = w.call("status")
            cap = status["recording_capability"]
            assert (
                cap["repeatability"]["profile"] == "mesen_nes_repeatable"
                and cap["repeatability"]["conditions_sha256"] == digest
            )
            assert cap["repeatability"]["origins"] == [
                "launch_first_instruction",
                "next_frame_boundary",
            ]
            assert (
                Path(handle["binary"]).resolve()
                == (args.native or default_binary()).resolve()
            )
            refs = []
            polls = 0
            first = None
            for i, frames in enumerate(parts):
                origin = "next_frame_boundary" if i else "launch_first_instruction"
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=dict(
                            origin=origin,
                            frames=frames,
                            event_classes=CLASSES,
                            output_root=str(folder),
                            require_repeatable=True,
                        ),
                    ),
                )
                assert ref["integrity"] == "complete", ref
                bundle = Path(ref["bundle_path"])
                manifest = json.loads((bundle / "manifest.json").read_bytes())
                assert (
                    manifest["runtime"]["execution_profile"]
                    == handle["execution_profile"]
                )
                refs.append(
                    dict(
                        ref,
                        **{
                            k: manifest["scope"][k]
                            for k in ("origin", "f_start", "f_end")
                        },
                    )
                )
                receipt = cli(
                    args,
                    "verify-controller-polls",
                    bundle,
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                )
                polls += receipt["polls"]
                if i == 0:
                    first = next(
                        row
                        for f in sorted((bundle / "events").glob("*.ndjson"))
                        for line in f.open()
                        if (row := json.loads(line))["class"] == CPU
                    )
                    registers = first["payload"]
                    pc = int.from_bytes(
                        raw[16 + raw[4] * 16384 - 4 : 16 + raw[4] * 16384 - 2], "little"
                    )
                    assert (
                        registers["pc"] == pc
                        and registers["ordinal"] == 0
                        and all(registers[k] == 0 for k in ("a", "x", "y"))
                        and registers["sp"] == 253
                        and registers["ps"] == 4
                    ), first
            if not args.rom:
                assert polls > 0
            indices.append(index(folder / "campaign.jsonl", refs))
            results.append(
                dict(
                    first=first,
                    polls=polls,
                    server=status["server_build"],
                    host=handle["host_build"],
                    revision=cap["revision"],
                )
            )
        finally:
            try:
                if handle:
                    w.call("stop", dict(launch_id=handle["launch_id"]))
            finally:
                w.process.close()
    comparison = cli(args, "compare-instruction-campaigns", *indices)
    assert (
        results[0]["first"] == results[1]["first"]
        and results[0]["polls"] == results[1]["polls"]
    )
    negatives = {}
    if args.controls:
        for name in ("ordinary", "pal", "mapper", "battery"):
            data = bytearray(raw)
            if name == "pal":
                if data[7] & 12 == 8:
                    data[12] = 1
                else:
                    data[9] |= 1
            elif name == "mapper":
                data[6] = (data[6] & 15) | 0x40
            elif name == "battery":
                data[6] |= 2
            path = out / (name + ".nes")
            path.write_bytes(data)
            folder = out / ("control-" + name)
            folder.mkdir()
            env = dict(
                os.environ,
                EMUCAP_REPO_ROOT=str(args.repo),
                EMUCAP_PORT=str(free_port()),
                EMUCAP_EMU_HOME=str(folder / "home"),
            )
            env.pop("MESEN_BIN", None)
            if args.native:
                env["MESEN_BIN"] = str(args.native.resolve())
            w = Witness(folder, env, args.bin / "emucap-mcp")
            try:
                w.process.initialize()
                if name == "ordinary":
                    h = w.launch_frozen("nes", path)
                    try:
                        assert not w.call("status")["recording_capability"].get(
                            "repeatability"
                        )
                    finally:
                        w.call("stop", dict(launch_id=h["launch_id"]))
                    negatives[name] = "ordinary power-on without repeatability"
                else:
                    response, failed = w.call_result(
                        "launch",
                        dict(
                            system="nes",
                            content_path=str(path),
                            start_frozen=True,
                            display=False,
                            sound=False,
                            execution_profile="repeatable",
                        ),
                    )
                    assert (
                        failed or not response.get("launched")
                    ) and "repeatable" in str(response), response
                    negatives[name] = response
            finally:
                w.process.close()
    return dict(
        controls=negatives,
        identity=hashlib.sha256(raw).hexdigest(),
        launches=results,
        comparison=comparison,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", choices=["nrom", "uxrom"], default="nrom")
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--controls", action="store_true")
    p.add_argument("--rom", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as td:
        print(json.dumps(run(args, Path(td))))
