"""Check physical opcode fetch offsets across NROM mirrors and reciprocal UxROM switches."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import sys

from nes_cartridge_forgery import check as forge

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

BLOCK = "nes_cartridge_fetch_block"
FENCE = "nes_cartridge_fetch_fence"
CLASSES = ["frame_boundary", BLOCK, FENCE, "frame_completed"]


def fixture(path, uxrom):
    n = 4 if uxrom else 1
    prg = bytearray([0xEA]) * (n * 0x4000)
    fixed = (n - 1) * 0x4000
    program = bytearray([0x78, 0xA9, 0x60, 0x8D, 0, 2, 0x20, 0, 2])
    for bank in range(3 if uxrom else 1):
        start = bank * 0x4000
        routine = (b"\xea" if bank == 2 else b"") + bytes([0xA9, 0x41 + bank, 0x60])
        prg[start : start + len(routine)] = routine
    if uxrom:
        for i, bank in enumerate([0, 1, 2, 1, 0]):
            program.extend(
                [0xA9, bank, 0x8D, 0, 0xFF, 0x20, 0, 0x80, 0x8D, 0x10 + i, 2]
            )
        # NES2 submapper 2 bus conflict: $FF01 drives 1, so written 3 selects bank 1.
        program.extend([0xA9, 3, 0x8D, 1, 0xFF, 0x20, 0, 0x80, 0x8D, 0x15, 2])
    else:
        program.extend([0x20, 0, 0x80, 0x20, 0, 0xC0])
    pc = 0xC100 + len(program)
    program.extend([0x4C, pc & 255, pc >> 8])
    prg[fixed + 0x100 : fixed + 0x100 + len(program)] = program
    prg[fixed + 0x3F00 : fixed + 0x3F02] = b"\xff\x01"
    prg[-6:] = bytes([0, 0xC1]) * 3
    h = bytearray(16)
    h[:4] = b"NES\x1a"
    h[4] = n
    if uxrom:
        h[6:9] = bytes([0x24, 8, 0x20])
    path.write_bytes(h + (bytes([0xA5]) * 512 if uxrom else b"") + prg)


def capture(a, d, rom, frames, addresses, uxrom):
    d.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    env.pop("MESEN_BIN", None)
    if a.binary:
        env["MESEN_BIN"] = str(a.binary.resolve())
    w = Witness(d, env, a.bin / "emucap-mcp")
    session = None
    results = []
    try:
        w.process.initialize()
        session = w.launch_frozen("nes", rom)
        status = w.call("status")
        advertised = {e["id"] for e in status["recording_capability"]["event_classes"]}
        if not frames:
            assert BLOCK not in advertised and FENCE not in advertised, status
            error = w.call("debug", dict(operation="record_window",
                           known_capability_revision=status["capability_revision"],
                           arguments=dict(origin="reset_release", frames=1,
                                          event_classes=CLASSES, output_root=str(d))), error=True)
            assert any(x in str(error).lower() for x in ("class", "unsupported")), error
            return {"unadvertised": [BLOCK,FENCE], "error":error}
        assert set(CLASSES) <= advertised, status
        for i, count in enumerate(frames):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary" if i else "reset_release",
                        frames=count,
                        event_classes=CLASSES,
                        output_root=str(d),
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            out = Path(ref["bundle_path"])
            manifest = json.loads((out / "manifest.json").read_text())
            cli = [
                a.bin / "emucap",
                "lookup-nes-cartridge-fetch",
                out,
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--rom",
                rom,
            ]
            if not addresses:
                for e in event_stream(out):
                    if e["class"] == BLOCK:
                        addresses = [
                            int.from_bytes(
                                bytes.fromhex(e["payload"]["data"])[28:30], "little"
                            )
                        ]
                        break
            report = {
                str(pc): json.loads(
                    subprocess.check_output([*cli, "--address", hex(pc)])
                )
                for pc in addresses
            }
            rows = hashlib.sha256()
            for e in event_stream(out):
                if e["class"] == BLOCK:
                    rows.update(bytes.fromhex(e["payload"]["data"]))
            results.append(
                dict(
                    queries=report,
                    stream_sha256=rows.hexdigest(),
                    runtime=manifest["runtime"],
                    bundle=str(out),
                    manifest_sha256=ref["manifest_sha256"],
                )
            )
        if uxrom:
            data = w.call(
                "read_memory",
                dict(memory_type="nesInternalRam", address=0x210, length=6),
            )
            assert bytes.fromhex(data["hex"]) == bytes(
                [0x41, 0x42, 0x43, 0x42, 0x41, 0x42]
            ), data
            results[-1]["guest_ram_0210"] = data["hex"]
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()
    return results


def event_stream(folder):
    for member in sorted((folder / "events").glob("*.ndjson")):
        with member.open() as f:
            for line in f:
                yield json.loads(line)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--stock", type=Path, help="supported original cartridge or accessory firmware")
    p.add_argument("--unsupported", type=Path, help="original cartridge with an out-of-scope mapper")
    p.add_argument("--scratch", type=Path)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    with tempfile.TemporaryDirectory(prefix="nes-cart-") as t:
        d = Path(t)
        if a.scratch:
            d = a.scratch.resolve()
            d.mkdir(exist_ok=False)
        result = {}
        for name in ["nrom", "uxrom"] + (["stock"] if a.stock else []):
            rom = a.stock.resolve() if name == "stock" else d / (name + ".nes")
            ux = name == "uxrom"
            addr = [] if name == "stock" else [0x8000, 0xC000, 0x0200]
            if name != "stock":
                fixture(rom, ux)
            split = capture(a, d / (name + "-split"), rom, [1, 1], addr, ux)
            whole = capture(a, d / (name + "-whole"), rom, [2], addr, ux)[0]
            digest = hashlib.sha256()
            for s in split:
                for e in event_stream(Path(s["bundle"])):
                    if e["class"] == BLOCK:
                        digest.update(bytes.fromhex(e["payload"]["data"]))
            assert digest.hexdigest() == whole["stream_sha256"]
            query = next(iter(whole["queries"].values()))
            assert query["verified_cartridge_fetches"] > 0
            if name != "stock":
                assert whole["queries"][str(0x200)]["query_non_cartridge_fetches"] == 1
                assert whole["queries"][str(0x200)]["locations"] == []
                loc = whole["queries"][str(0x8000)]["locations"]
                assert [r["file_offset"] for r in loc] == (
                    [528, 528 + 0x4000, 528 + 0x8000] if ux else [16]
                )
                assert [r["occurrences"] for r in loc] == ([2, 3, 1] if ux else [1])
                if ux:
                    assert [r["opcode"] for r in loc] == [0xA9, 0xA9, 0xEA]
                else:
                    assert (
                        whole["queries"][str(0xC000)]["locations"][0]["file_offset"]
                        == 16
                    )
            result[name] = dict(split=split, whole=whole)
            if ux:
                result[name]["rejections"] = forge(a.bin / "emucap", Path(split[0]["bundle"]), rom)
        if a.unsupported:
            result["unsupported"] = capture(a, d/"unsupported", a.unsupported.resolve(), [], [], False)
        a.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
