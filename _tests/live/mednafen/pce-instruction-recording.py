#!/usr/bin/env python3
"""Trace real HuC6280 speed changes, remapped instruction fetches and a continued TII."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from dispatch_window import dispatch_window


def cartridge(path, block):
    image = bytearray(32768)
    # Reset page MPR7=0. Map page 2 first to ROM bank 1, then ROM bank 2.
    prologue = bytes.fromhex("ea d4 ea 54 ea a901 5304 4c0040 a902 5304 4c0040")
    image[:len(prologue)] = prologue
    image[0x2000:0x2005] = bytes.fromhex("a211 4c0ce0")
    image[0x4000:0x4005] = bytes.fromhex("a022 4c13e0")
    # Map MPR1 to WRAM and copy a full bank at low speed across a frame boundary.
    ending = bytes.fromhex("a9f8 5302 7300e000200020 80fe") if block else bytes.fromhex("80fe")
    image[len(prologue):len(prologue) + len(ending)] = ending
    image[0x1ffe:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(image)


def verify(binary, out):
    out.mkdir(parents=True, exist_ok=False)
    bundles = out / "bundles"
    bundles.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(out / "home"),
               EMUCAP_REPO_ROOT=str(ROOT), MEDNAFEN_BIN=str(binary))
    w = Witness(out, env)
    results = []
    try:
        w.process.initialize()
        w.call("bootstrap")
        for label in ("bank", "repeat", "block"):
            cart = out / (label + ".pce")
            cartridge(cart, label == "block")
            launch = w.call("launch", dict(system="pce", content_path=str(cart),
                            start_frozen=True, display=False, sound=False))
            try:
                assert launch["host_build"]["binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()
                status = w.call("status")
                def record(origin):
                    return dispatch_window(w.call, ROOT / "target/release/emucap", bundles,
                                           status, origin, "pce", 24)
                receipt, fences, digest, first = record("reset_release")
                data = [e["payload"] for e in first]
                assert [(e["pc"], e["opcode"]) for e in data[:5]] == [
                    (0xe000, 0xea), (0xe001, 0xd4), (0xe002, 0xea), (0xe003, 0x54), (0xe004, 0xea)]
                ticks = [e["clock"]["tick"] for e in first[:6]]
                assert [b-a for a,b in zip(ticks,ticks[1:])] == [24,27,6,18,24], ticks
                assert [e["speed"] for e in data[:5]] == [0,0,1,1,0]
                assert [(e["mpr2"],e["physical"],e["opcode"]) for e in data if e["pc"]==0x4000] == [
                    (1,0x2000,0xa2),(2,0x4000,0xa0)]
                image = cart.read_bytes()
                for event in data:
                    pc = event["pc"]
                    bank = event[f"mpr{pc >> 13}"]
                    assert event["physical"] == (bank << 13) | (pc & 0x1fff)
                    assert image[event["physical"]] == event["opcode"]
                assert (data[14]["x"], data[14]["y"]) == (0x11, 0x22)
                again, next_fences, _, more = record("next_frame_boundary")
                assert fences[1]["clock"] == next_fences[0]["clock"]
                assert all(fences[1]["payload"][k] == next_fences[0]["payload"][k] for k in ("ordinal","epoch"))
                if label != "block":
                    assert len(receipt["chunks"]) > 1 and len(again["chunks"]) > 1
                if label == "repeat":
                    assert digest == results[0]["digest"]
                if label == "block":
                    assert data[-1]["opcode"] == 0x73 and len(data) == receipt["instruction_records"]
                    assert more and more[0]["payload"]["pc"] == data[-1]["pc"]+7
                results.append(dict(label=label, digest=digest, ticks=ticks, first=receipt,
                                    next=again, seam=fences[1], first_ops=data))
            finally:
                w.call("stop", {"launch_id":launch["launch_id"]})
    finally:
        w.process.close()
    (out / "result.json").write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    verify(a.binary.resolve(strict=True), a.output.resolve())
