#!/usr/bin/env python3
"""Trace firmware reset, cartridge handoff and every guest IM2 VBlank service."""

import argparse
import json
import os
from pathlib import Path
import tempfile

from z80_recording import ROOT, PROFILES, Witness, free_port
import campaign_stream

CPU = "msx_z80_cartridge_instruction"
SETUP = bytes.fromhex(
    "f3 3100e0 210000 110000 2200c1 ed5302c1 "  # DI, SP, two counters in RAM.
    "3e41 ed47 ed5e db99 3ee0 d399 3e81 d399 fb c36040"  # IM2, VDP register 1, EI.
)
FOREGROUND = bytes.fromhex("76 13 ed5302c1 18f8")  # HALT, count a return, repeat.
HANDLER = bytes.fromhex(
    "db99 3204c1 23 2200c1 fb ed4d"
)  # Save status and count the IRQ.
SERVICE = (
    0x4242,
    0x4244,
    0x4247,
    0x4248,
    0x424B,
    0x424C,
    0x4061,
    0x4062,
    0x4066,
    0x4060,
)


def cartridge(file):
    image = bytearray(16384)
    image[:4] = b"AB\x10\x40"
    image[0x10 : 0x10 + len(SETUP)] = SETUP
    image[0x60 : 0x60 + len(FOREGROUND)] = FOREGROUND
    # Every possible interrupt acknowledge byte selects the same IM2 handler.
    image[0x100:0x201] = bytes([0x42]) * 257
    image[0x242 : 0x242 + len(HANDLER)] = HANDLER
    file.write_bytes(image)
    return image


class Guest:
    def __init__(self, image):
        self.image = image
        self.ordinal = 0
        self.entry = None
        self.parked = False
        self.slot = 0
        self.count = 0
        self.last_frame = None

    def check(self, event):
        p = event["payload"]
        pc = p["pc"]
        frame = event["frame"]
        assert p["ordinal"] == self.ordinal
        if self.ordinal == 0:
            assert pc == 0 and p["source_kind"] != 1 and p["sp"] == 65535, p
        self.ordinal += 1
        if self.entry is None:
            if p["source_kind"] != 1:
                return
            assert pc == 0x4010 and p["opcode"] == 0xF3
            self.entry = (frame, p["ordinal"], event["clock"]["tick"])
        assert (
            p["source_kind"] == 1
            and p["rom_offset"] == pc - 0x4000
            and p["opcode"] == self.image[pc - 0x4000]
        ), p
        if not self.parked:
            if pc == 0x4060:
                assert (
                    p["im"] == 2
                    and p["iff1"]
                    and p["sp"] == 0xE000
                    and p["hl"] == p["de"] == 0
                )
                self.parked = True
            return
        k = self.slot
        assert pc == SERVICE[k] and p["i"] == 0x41 and p["im"] == 2, (k, p)
        assert p["sp"] == (0xDFFE if k < 6 else 0xE000) and p["iff1"] == (k >= 5), p
        assert p["hl"] == ((self.count + (k >= 3)) & 0xFFFF) and p["de"] == (
            (self.count + (k >= 7)) & 0xFFFF
        ), p
        if k == 0:
            assert self.last_frame is None or frame == self.last_frame + 1, (
                self.last_frame,
                frame,
            )
            self.last_frame = frame
        if k == 1:
            assert (p["af"] >> 8) & 0x80, p  # Status 0 VBlank flag sampled at IN.
        self.slot = (k + 1) % len(SERVICE)
        if not self.slot:
            self.count += 1


def run(top, cart, image, args, verifier, number, limit):
    folder = top / str(number)
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    if args.firmware:
        env["EMUCAP_OPENMSX_FIRMWARE"] = str(args.firmware.resolve(strict=True))
    witness = Witness(folder, env, args.bin / "emucap-mcp")
    handle = None
    guest = Guest(image)
    start = windows = peak = 0
    try:
        witness.process.initialize()
        handle = witness.launch_frozen(args.system, cart, freeze_after_attach=True)
        st = witness.call("status")
        # A host may attach on a later VDP field. The emulated BIOS and RAM at
        # warm reset must have advanced from power-on to the same absolute field.
        reset_frame = 8
        native = st["recording"]
        if native["frame_domain"] != "openmsx.vdp_frame_count" or not (
            0 <= native["frame"] < reset_frame
        ):
            raise ValueError(
                f"cannot reach reset preparation field {reset_frame}: {native}"
            )
        prepared = witness.call(
            "step", dict(unit="frames", count=reset_frame - native["frame"])
        )
        st = witness.call("status")
        if prepared["status"] != "completed" or st["recording"]["frame"] != reset_frame:
            raise ValueError(f"failed to park on VDP field {reset_frame}: {prepared}")
        assert limit <= st["recording_capability"]["limits"]["max_frames"]
        campaign_stream.begin(verifier, "reset_release", 0, args.frames)
        while start < args.frames:
            # The BIOS executes far more instructions per VDP field than the
            # parked cartridge. Stay within the declared native event limits.
            n = min(
                args.frames - start, limit if guest.entry else min(limit, number + 2)
            )
            cold = start == 0
            ref = witness.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        frames=n,
                        origin="reset_release" if cold else "next_frame_boundary",
                        event_classes=[
                            "frame_boundary",
                            CPU,
                            "msx_z80_reset_fence"
                            if cold
                            else "msx_z80_instruction_fence",
                            "frame_completed",
                        ],
                        output_root=str(folder),
                    ),
                ),
            )
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            for path in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
                with path.open("rb") as source:
                    for e in map(json.loads, source):
                        if e["class"] == CPU:
                            guest.check(e)
            windows += 1
            start += n
            peak = max(peak, ref["bytes"])
            campaign_stream.release_window(
                verifier, ref, folder, number, windows, start
            )
        ram = bytes.fromhex(
            witness.call(
                "read_memory", dict(memory_type="memory", address=0xC100, length=5)
            )["hex"]
        )
        assert guest.entry and guest.parked and guest.count and guest.slot == 0
        assert (
            guest.last_frame == args.frames - 1
            and ram[:4] == (guest.count & 0xFFFF).to_bytes(2, "little") * 2
            and ram[4] & 0x80
        ), ram.hex()
    finally:
        try:
            if handle:
                witness.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            witness.process.close()
    return dict(
        cartridge_entry=guest.entry,
        dispatches=guest.ordinal,
        services=guest.count,
        final_ram=ram.hex(),
    ), peak


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", choices=PROFILES, required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--firmware", type=Path)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    a = p.parse_args()
    a.bin = a.bin.resolve()
    if a.frames < 2:
        p.error("interval must include the BIOS boot and guest VBlank handler")
    with tempfile.TemporaryDirectory(prefix="emucap-msx-vblank-") as scratch:
        top = Path(scratch)
        cart = top / "vblank.rom"
        image = cartridge(cart)
        with campaign_stream.compare(a.bin / "emucap") as verifier:
            x, first_peak = run(top, cart, image, a, verifier, 1, 12)
            y, second_peak = run(top, cart, image, a, verifier, 2, 16)
            proof = campaign_stream.finish(verifier)
        assert x == y and x["dispatches"] == proof["first"]["instruction_records"]
        a.output.write_text(
            json.dumps(
                dict(
                    system=a.system,
                    guest=x,
                    largest_event_window_bytes=[first_peak, second_peak],
                    comparison=proof,
                ),
                indent=2,
            )
            + "\n"
        )


if __name__ == "__main__":
    main()
