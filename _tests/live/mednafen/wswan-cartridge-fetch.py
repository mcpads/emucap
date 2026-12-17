"""Verify WonderSwan cartridge byte ownership at the actual V30MZ first fetch."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zlib

from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

CPU = "wswan_cartridge_instruction"
FENCE = CPU + "_fence"


def cartridge(path, mode):
    # Three banks in a four-bank array. Non-aligned files also leave trailing zeros.
    rom = bytearray(0x30000 if mode == "banks" else 0x2FFF5)
    if mode == "wsr":
        rom = bytearray(65536)
        rom[-32:-28] = b"WSRF"
        path.write_bytes(rom)
        return
    if mode == "wonderwitch":
        rom = bytearray(524288)
        rom[0x70000:0x70005] = b"ELISA"
        rom[-16:] = bytes.fromhex("ea000000f000000061fd873600000000")
        assert zlib.crc32(rom[-16:]) == 0x0D05ED64
        path.write_bytes(rom)
        return
    if mode == "loader-patch":
        rom = bytearray(1 << 20)
        rom[-10], rom[-8], rom[-2], rom[-1] = 1, 0x27, 0xE1, 0x8D
        rom[-16:-11] = bytes.fromhex("ea e8ff 00f0")
        # The Conan loader patch replaces the primary 0x00 here with 0xea.
        path.write_bytes(rom)
        return
    code = bytearray.fromhex("31 c0 8e d0 bc 0018 8e d8")  # SS=DS=0, SP=1800.
    if mode == "banks":
        for bank in (1, 2, 3):
            code.extend(bytes.fromhex(f"b0 {bank:02x} e6 c2 9a 0030 0020"))
        code.extend(bytes.fromhex("b0 02 e6 c3 9a 0030 0030"))  # Separate C3 window.
        # Execute NOP/RETF in working RAM, then in battery-backed cartridge SRAM.
        code.extend(bytes.fromhex("c7 06 0004 90cb 9a 0004 0000"))
        code.extend(bytes.fromhex("b8 0010 8e c0 26 c7 06 0004 90cb 9a 0004 0010"))
        code.extend(bytes.fromhex("eb fe"))
        for offset, opcode in ((0x3000, 0x43), (0x13000, 0x43), (0x23000, 0x42)):
            rom[offset : offset + 2] = bytes((opcode, 0xCB))
        rom[-5] = 1  # Header field 5, standard 8KiB SRAM.
    elif mode == "leading":
        # The opcode lies at the last 0xFF padding byte. The ModRM is
        # genuinely backed by the next (C3) bank, making FF C0 an INC AX.
        rom[0:2] = bytes.fromhex("c0 f4")
        code.extend(bytes.fromhex("b0 01 e6 c3 b0 00 e6 c2 ea 0f00 ff2f"))
    else:
        code.extend(bytes.fromhex("ea f8ff 00f0"))
    rom[0x20000 : 0x20000 + len(code)] = code
    rom[0x2FFF0:0x2FFF5] = bytes.fromhex("ea 0000 00f0")
    if mode == "banks":
        rom[-2:] = (sum(rom[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(rom)


def events(bundle):
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as lines:
            yield from map(json.loads, lines)


def trajectory(bundles):
    digest = hashlib.sha256()
    start_tick = start_ordinal = None
    fences, rows = [], 0
    for bundle in bundles:
        for event in events(bundle):
            p = event["payload"]
            if event["class"] == FENCE:
                fences.append(
                    [
                        p["ordinal"],
                        event["clock"]["tick"],
                        p["fetch_rows"],
                        p["native_fetch_sha256"],
                    ]
                )
            if event["class"] != CPU:
                continue
            if start_tick is None:
                start_tick, start_ordinal = event["clock"]["tick"], p["ordinal"]
            assert p.pop("ordinal") - start_ordinal == rows
            p.pop("epoch")
            digest.update(
                json.dumps(
                    [event["clock"]["tick"] - start_tick, p],
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode()
                + b"\n"
            )
            rows += 1
    return dict(rows=rows, digest=digest.hexdigest(), fences=fences)


def check(args, mode, rom):
    out = args.output / mode
    out.mkdir()
    w = Witness(
        out,
        host_environment(
            args.binary,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(out / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="wswan",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, args.binary)

        def record(origin, frames=1):
            cap = w.call("status")
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=cap["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=frames,
                        event_classes=["frame_boundary", CPU, FENCE, "frame_completed"],
                        output_root=str(out),
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            bundle = Path(ref["bundle_path"])
            verify_bundle_host(bundle, launch)
            assert (
                hashlib.sha256((bundle / "manifest.json").read_bytes()).hexdigest()
                == ref["manifest_sha256"]
            )
            return bundle

        def lookup(bundle, pc, image=rom, error=None):
            command = [
                args.bin / "emucap",
                "lookup-wswan-cartridge-fetch",
                bundle,
                "--manifest-sha256",
                hashlib.sha256((bundle / "manifest.json").read_bytes()).hexdigest(),
                "--rom",
                image,
                "--address",
                hex(pc),
            ]
            if error is None:
                return json.loads(subprocess.check_output(command))
            result = subprocess.run(command, text=True, capture_output=True)
            assert result.returncode and error in result.stderr, result.stderr

        if mode in ("wsr", "wonderwitch"):
            status = w.call("status")
            assert not status.get("input_poll_capability")
            assert "queue_input_poll_replay" not in status["methods"]
            classes = [
                e["id"]
                for e in status["recording_capability"]["event_classes"]
            ]
            assert (
                "wswan_cpu_instruction" in classes
                and CPU not in classes
                and FENCE not in classes
            )
            (out / "result.json").write_text(
                json.dumps({"advertised_classes": classes}) + "\n"
            )
            return
        first = record("reset_release")
        pc = {
            "banks": 0x23000,
            "leading": 0x2FFFF,
            "trailing": 0xFFFF8,
            "loader-patch": 0xFFFE8,
            "retail": 0xFFFF0,
        }[mode]
        result = lookup(first, pc)
        if mode == "banks":
            assert [(p["file_offset"], p["opcode"]) for p in result["locations"]] == [
                (0x3000, 0x43),
                (0x13000, 0x43),
                (0x23000, 0x42),
            ]
            assert lookup(first, 0x33000)["locations"][0]["file_offset"] == 0x13000
            for ram in (0x400, 0x10400):
                r = lookup(first, ram)
                assert (
                    r["pc_fetches_without_primary_source"] == 1 and not r["locations"]
                ), r
            # Change the file offset to a genuinely identical byte in a second bank.
            for alter_bank in (False, True):
                bundle = (
                    out
                    / ("wrong-selector-and-offset" if alter_bank else "wrong-offset")
                    / first.name
                )
                shutil.copytree(first, bundle)
                m = json.loads((bundle / "manifest.json").read_text())
                member = next(x for x in m["members"] if x["role"] == "events")
                file = bundle / member["path"]
                lines = list(map(json.loads, file.read_bytes().splitlines()))
                p = next(
                    e["payload"]
                    for e in lines
                    if e["class"] == CPU and e["payload"]["pc"] == pc
                )
                assert p["file_offset"] == 0x3000 and p["bank2"] == 1
                p["file_offset"] = 0x13000
                if alter_bank:
                    p["bank2"] = 2
                raw = b"".join(
                    json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in lines
                )
                file.write_bytes(raw)
                member.update(bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
                (bundle / "manifest.json").write_text(
                    json.dumps(m, separators=(",", ":"))
                )
                lookup(
                    bundle,
                    pc,
                    error="fetch count or digest differs"
                    if alter_bank
                    else "selected cartridge bank",
                )
            wrong = out / "different.ws"
            media = bytearray(rom.read_bytes())
            media[0x17000] ^= 1
            wrong.write_bytes(media)
            lookup(first, pc, wrong, error="differs from managed primary input")
        elif mode == "retail":
            assert result["locations"] and result["verified_cartridge_fetches"]
        else:
            assert (
                not result["locations"] and result["pc_fetches_without_primary_source"]
            ), result

        if mode in ("banks", "retail"):
            state = out / "entry.mcs"
            w.call("save_state", dict(path=str(state)))
            split = [record("next_frame_boundary"), record("next_frame_boundary")]
            for bundle in split:
                lookup(bundle, pc)
            w.call("load_state", dict(path=str(state)))
            joined = record("next_frame_boundary", 2)
            lookup(joined, pc)
            left, right = trajectory(split), trajectory([joined])
            assert left["digest"] == right["digest"] and left["rows"] == right["rows"]
            assert left["fences"][1][:2] == left["fences"][2][:2]
            assert right["fences"][-1][2] == left["fences"][1][2] + left["fences"][3][2]
            result.update(split=left, joined=right)
            if mode == "banks":
                # The debugger overwrites the very same byte. Its new owner is
                # distinguishable from an immutable file even when the value matches.
                opcode = next(e["payload"] for e in events(joined) if e["class"] == CPU)
                assert opcode["opcode"] == 0xEB
                w.call(
                    "write_memory",
                    dict(memory_type="physical", address=opcode["pc"], hex="eb"),
                )
                changed = lookup(record("next_frame_boundary"), opcode["pc"])
                assert (
                    not changed["locations"]
                    and changed["pc_fetches_without_primary_source"]
                    == changed["instruction_records"]
                )
                result["rewritten_instructions"] = changed["instruction_records"]
        (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument(
        "--content",
        type=Path,
        help="Also check a privately supplied commercial cartridge",
    )
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    for mode in ("banks", "leading", "trailing", "loader-patch", "wsr", "wonderwitch"):
        rom = args.output / (mode + ".ws")
        cartridge(rom, mode)
        check(args, mode, rom)
    if args.content:
        check(args, "retail", args.content.resolve(strict=True))
