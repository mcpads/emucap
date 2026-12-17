#!/usr/bin/env python3
"""Record reset, OAM DMA and the guest's VBlank NMI/RTI over two launches."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import campaign_stream
from observation_speed import ROOT, Witness, free_port

CPU = "nes_rp2a03_dispatch"
CLASSES = ["frame_boundary", CPU, "mesen_instruction_counter_fence", "frame_completed"]
BASE = 0xC000
LOOP = 0xC080
NMI = 0xC100
# $00/$01 count NMI services. $02 holds PPUSTATUS, $03 holds the resumed count.
SETUP = bytes.fromhex(
    "78 d8 a2ff 9a a900 8500 8501 8502 8503 a200 "
    "8a 29e3 9d0002 e8 d0f7 "  # Fill page 2 with a pattern valid in all OAM lanes.
    "a902 a202 8d1440 2c0220 10f8 ca d0f5 "  # Wait for two VBlanks with DMA.
    "a980 8d0020 a902 4c80c0"
)
# Both absolute stores take four cycles. Only the $4014 write requests sprite DMA.
FOREGROUND = bytes.fromhex("8d1440 a400 8403 8d0400 a400 8403 4c80c0")
FOREGROUND_NEXT = {0: 3, 3: 5, 5: 7, 7: 10, 10: 12, 12: 14, 14: 0}
HANDLER = bytes.fromhex("48 ad0220 8502 e600 d002 e601 68 40")


def cartridge(path):
    prg = bytearray([0xEA]) * 16384
    for addr, data in ((BASE, SETUP), (LOOP, FOREGROUND), (NMI, HANDLER)):
        prg[addr - BASE : addr - BASE + len(data)] = data
    prg[-6:] = bytes.fromhex("00c1 00c0 00c2")
    path.write_bytes(b"NES\x1a\x01\x00" + bytes(10) + prg)
    return prg


class Trace:
    def __init__(self):
        self.instructions = self.services = self.returns = self.dma_writes = 0
        self.expected_pc = None
        self.interrupted = None
        self.last_nmi_frame = self.last_tick = self.last_pc = self.prior_pc = None
        self.dma_spacing = Counter()
        self.control_spacing = Counter()

    def observe(self, event, prg):
        p = event["payload"]
        pc, tick, frame = p["pc"], event["clock"]["tick"], event["frame"]
        assert pc >= BASE and p["opcode_prefix"] == prg[pc - BASE], p
        if self.instructions == 0:
            assert pc == BASE and p["ordinal"] == 0
        self.instructions += 1
        if pc == NMI:
            assert self.expected_pc is not None and self.interrupted is None
            self.interrupted = self.expected_pc
            assert p["sp"] == 0xFC and p["a"] == 2 and p["ps"] & 4, p
            if self.last_nmi_frame is not None:
                assert frame == self.last_nmi_frame + 1
            self.last_nmi_frame = frame
            self.services += 1
            self.expected_pc = NMI + 1
        else:
            if self.expected_pc is not None:
                assert pc == self.expected_pc, (self.expected_pc, p)
            if pc - LOOP in FOREGROUND_NEXT:
                assert p["a"] == 2 and p["sp"] == 0xFF, p
                self.expected_pc = LOOP + FOREGROUND_NEXT[pc - LOOP]
                if pc == LOOP:
                    self.dma_writes += 1
                elif pc == LOOP + 5 and (self.prior_pc, self.last_pc) == (
                    LOOP,
                    LOOP + 3,
                ):
                    self.dma_spacing[tick - self.last_tick] += 1
                elif pc == LOOP + 12 and (self.prior_pc, self.last_pc) == (
                    LOOP + 7,
                    LOOP + 10,
                ):
                    self.control_spacing[tick - self.last_tick] += 1
            elif self.interrupted is not None:
                if pc == NMI + 4:
                    assert p["a"] & 0x80 and p["sp"] == 0xFB, p
                next_pc = {
                    1: 4,
                    4: 6,
                    6: 8,
                    8: 12 if self.services % 256 else 10,
                    10: 12,
                    12: 13,
                }
                if pc == NMI + 13:
                    assert p["sp"] == 0xFC and p["a"] == 2
                    self.expected_pc, self.interrupted = self.interrupted, None
                    self.returns += 1
                else:
                    self.expected_pc = NMI + next_pc[pc - NMI]
            else:
                assert BASE <= pc < BASE + len(SETUP), p
        self.prior_pc, self.last_pc, self.last_tick = self.last_pc, pc, tick

    def finish(self, frames, ram, oam):
        assert self.services == self.returns == int.from_bytes(ram[:2], "little")
        assert self.services == frames - 2 and self.last_nmi_frame == frames - 1
        assert set(self.dma_spacing) <= {516, 517} and set(self.control_spacing) == {3}
        for histogram in (self.dma_spacing, self.control_spacing):
            assert sum(histogram.values()) >= self.dma_writes - self.services - 2
        assert ram[2] & 0x80 and ram[3] in {
            self.services & 255,
            (self.services - 1) & 255,
        }
        assert ram[4] == 2
        assert oam == bytes(i & 0xE3 for i in range(256)), oam.hex()
        return dict(
            instructions=self.instructions,
            services=self.services,
            returns=self.returns,
            dma_writes=self.dma_writes,
            dma_load_ticks=dict(self.dma_spacing),
            control_load_ticks=dict(self.control_spacing),
            final_ram=ram.hex(),
        )


def run(a, root, rom, prg, verifier, number, size):
    folder = root / str(number)
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
    )
    env.pop("MESEN_BIN", None)
    witness = Witness(folder, env, a.bin / "emucap-mcp")
    handle = None
    trace = Trace()
    try:
        witness.process.initialize()
        handle = witness.launch_frozen("nes", rom)
        st = witness.call("status")
        campaign_stream.begin(verifier, "launch_first_instruction", 0, a.frames)
        for i, start in enumerate(range(0, a.frames, size), 1):
            count = min(a.frames - start, size)
            ref = witness.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary"
                        if start
                        else "launch_first_instruction",
                        frames=count,
                        event_classes=CLASSES,
                        limits=dict(max_host_ms=120000),
                        output_root=str(folder),
                    ),
                ),
            )
            path = Path(ref["bundle_path"])
            if ref["integrity"] != "complete" or ref["dropped"]:
                manifest = json.loads((path / "manifest.json").read_bytes())
                raise RuntimeError(f"run {number} frame {start}: {manifest['terminal']}")
            for f in sorted((path / "events").glob("*.ndjson")):
                with f.open("rb") as stream:
                    for e in map(json.loads, stream):
                        if e["class"] == CPU:
                            trace.observe(e, prg)
            campaign_stream.release_window(
                verifier, ref, folder, number, i, start + count
            )

        def memory(kind, length):
            return bytes.fromhex(
                witness.call(
                    "read_memory", dict(memory_type=kind, address=0, length=length)
                )["hex"]
            )

        return trace.finish(
            a.frames, memory("nesInternalRam", 5), memory("nesSpriteRam", 256)
        )
    finally:
        try:
            if handle:
                witness.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            witness.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument("--windows", nargs=2, type=int, default=[15, 16])
    parser.add_argument("--output", type=Path, required=True)
    a = parser.parse_args()
    if not 0 < min(a.windows) < max(a.windows) < a.frames or a.frames < 8:
        parser.error(
            "choose two distinct window sizes smaller than the interval of at least 8 fields"
        )
    a.bin = a.bin.resolve()
    with tempfile.TemporaryDirectory(prefix="emucap-nes-oam-campaign-") as temp:
        root = Path(temp)
        rom = root / "vblank.nes"
        prg = cartridge(rom)
        with campaign_stream.compare(a.bin / "emucap") as verifier:
            observations = [
                run(a, root, rom, prg, verifier, i, size)
                for i, size in enumerate(a.windows, 1)
            ]
            proof = campaign_stream.finish(verifier)
        assert observations[0] == observations[1]
        assert observations[0]["instructions"] == proof["first"]["instruction_records"]
        a.output.write_text(
            json.dumps(dict(guest=observations[0], comparison=proof), indent=2) + "\n"
        )


if __name__ == "__main__":
    main()
