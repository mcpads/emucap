#!/usr/bin/env python3
"""Follow the repeatable PSP module entry and each VBlank wait across independent boots."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from dispatch_recording import ROOT, OP, FENCE, Witness, free_port
from primary_module import FENCE as MODULE_FENCE
import campaign_stream

# Offsets in the generated PRX. The untaken branch-likely annuls offset 0x10.
# The relocated display import contains JR RA and the loader-installed syscall.
BODY = (0, 4, 8, 12, 20, 24, 28, 32, 36, 0x6818, 0x681C)
RETURN = (40, 44)
IDLE = 0x08000000


class VBlankTrace:
    def __init__(self, entry):
        self.entry = entry
        self.frames = 0
        self.ordinal = 0
        self.idle = 0
        self.idle_slot = 0
        self.initial_s0 = None
        self.last_wait = None
        self.wait_spans = []

    def window(self, bundle, length):
        paths = {}
        for segment in sorted((bundle / "events").glob("*.ndjson")):
            with segment.open("rb") as rows:
                for e in map(json.loads, rows):
                    if e["class"] != OP:
                        continue
                    p = e["payload"]
                    frame = e["frame"]
                    tick = e["clock"]["tick"]
                    pc = p["pc"]
                    assert self.frames <= frame < self.frames + length, e
                    assert p["ordinal"] == self.ordinal, e
                    if self.ordinal == 0:
                        assert (pc, tick, p["opcode"]) == (self.entry, 0, 0x3C083F80), e
                    self.ordinal += 1
                    if IDLE <= pc <= IDLE + 8:
                        assert pc == IDLE + 4 * self.idle_slot and p["delay_slot"] == (
                            self.idle_slot == 2
                        ), e
                        if self.idle_slot == 2:
                            assert p["opcode"] & 0xFC00003F == 0x0C, e
                        else:
                            assert (
                                p["opcode"] == (0x3C1F0800, 0x03E00008)[self.idle_slot]
                            ), e
                        self.idle_slot = (self.idle_slot + 1) % 3
                        self.idle += 1
                        continue
                    offset = pc - self.entry
                    offsets = paths.setdefault(frame, [])
                    offsets.append(offset)
                    regs = struct.unpack("<32I", bytes.fromhex(p["gpr_le"]))
                    if self.initial_s0 is None:
                        self.initial_s0 = regs[16]
                    assert (
                        regs[16]
                        == (
                            self.initial_s0
                            + frame
                            + (offset in (28, 32, 36, 0x6818, 0x681C))
                        )
                        & 0xFFFFFFFF
                    ), e
                    assert p["delay_slot"] == (offset in (24, 36, 44, 0x681C)), e
                    if offset == 12:
                        assert regs[9] == 0x3F800000, e
                    elif offset == 0x681C:
                        assert (
                            regs[4] == 1
                            and regs[31] == self.entry + 40
                            and p["opcode"] & 0xFC00003F == 0x0C
                        ), e
                        self.last_wait = tick
                    elif offset == 40:
                        assert (
                            self.last_wait is not None
                            and tick > self.last_wait
                            and regs[2] == 0
                        ), e
                        self.wait_spans.append(tick - self.last_wait)
        for frame in range(self.frames, self.frames + length):
            assert tuple(paths[frame]) == (RETURN if frame else ()) + BODY, (
                frame,
                paths[frame],
            )
        self.frames += length

    def result(self):
        assert len(self.wait_spans) == self.frames - 1
        assert self.ordinal - self.idle == len(BODY) * self.frames + len(RETURN) * (
            self.frames - 1
        )
        return dict(
            frames=self.frames,
            dispatches=self.ordinal,
            kernel_idle_dispatches=self.idle,
            program_dispatches=self.ordinal - self.idle,
            wait_calls=self.frames,
            wait_returns=len(self.wait_spans),
            wait_ticks=[min(self.wait_spans), max(self.wait_spans)],
        )


def run(folder, cart, frames, partition, bins, verifier, campaign_number):
    folder.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PSP_BRIDGE_BIN=str(bins / "emucap-ppsspp-bridge"),
    )
    env.pop("EMUCAP_PPSSPP_BIN", None)
    w = Witness(folder, env, bins / "emucap-mcp")
    h = None
    window = 0
    peak_window_bytes = 0
    try:
        w.process.initialize()
        h = w.launch_frozen("psp", cart, execution_profile="repeatable")
        st = w.call("status")
        launch = st["launch_start"]
        assert (
            launch["controlled"]
            and int(launch["ordinal"]) == 0
            and int(launch["tick"]) == 0
        )
        assert partition <= st["recording_capability"]["limits"]["max_frames"]
        trace = VBlankTrace(launch["pc"])
        campaign_stream.begin(verifier, "launch_first_instruction", 0, frames)
        while trace.frames < frames:
            cold = trace.frames == 0
            n = 1 if cold else min(partition, frames - trace.frames)
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        frames=n,
                        origin="launch_first_instruction"
                        if cold
                        else "next_frame_boundary",
                        require_repeatable=True,
                        event_classes=[
                            "frame_boundary",
                            OP,
                            MODULE_FENCE if cold else FENCE,
                            "frame_completed",
                        ],
                        limits=dict(max_host_ms=120000),
                        output_root=str(folder),
                    ),
                ),
            )
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            bundle = Path(ref["bundle_path"])
            trace.window(bundle, n)
            window += 1
            campaign_stream.release_window(
                verifier, ref, folder, campaign_number, window, trace.frames
            )
            peak_window_bytes = max(peak_window_bytes, ref["bytes"])
    finally:
        try:
            if h:
                w.call("stop", dict(launch_id=h["launch_id"]))
        finally:
            w.process.close()
    return trace.result(), peak_window_bytes


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", nargs=2, type=int, default=(15, 16))
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    args = p.parse_args()
    if (
        args.frames < 3
        or not 1 <= min(args.windows) < max(args.windows) <= 16
        or min(args.windows) >= args.frames - 1
    ):
        p.error(
            "choose two distinct window sizes in 1..16 that partition the interval differently after the launch field"
        )
    bins = args.bin.resolve()
    with tempfile.TemporaryDirectory(prefix="emucap-psp-vblank-") as scratch:
        top = Path(scratch).resolve()
        rom = top / "wait.prx"
        subprocess.run(
            [
                sys.executable,
                ROOT / "_tests/native/psp-dispatch-fixture.py",
                "--source",
                ROOT / "adapters/ppsspp/work/ppsspp",
                "--output",
                rom,
            ],
            check=True,
        )
        with campaign_stream.compare(bins / "emucap") as verifier:
            observations = [
                run(top / str(size), rom, args.frames, size, bins, verifier, i)
                for i, size in enumerate(args.windows, 1)
            ]
            comp = campaign_stream.finish(verifier)
        (obs, first_peak), (other, second_peak) = observations
        assert obs == other
        for span in (comp["first"], comp["second"]):
            module = span["psp_launch_module"]
            assert (
                span["start"] == dict(ordinal=0, tick=0)
                and span["end"]["ordinal"] == obs["dispatches"]
            )
            assert (
                module["f_end"] == 1
                and module["module"]["content_sha256"]
                == hashlib.sha256(rom.read_bytes()).hexdigest()
            )
        args.output.write_text(
            json.dumps(
                dict(
                    windows=args.windows,
                    observations=obs,
                    largest_event_window_bytes=[first_peak, second_peak],
                    comparison=comp,
                ),
                indent=2,
            )
            + "\n"
        )


if __name__ == "__main__":
    main()
