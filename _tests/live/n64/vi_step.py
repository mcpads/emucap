#!/usr/bin/env python3
"""Step native VI callbacks and rendered tasks independently on the bundled stock ROM."""
import argparse
import json
import os
import tempfile
from pathlib import Path

from dispatch_recording import ROOT, Witness, core_binary, free_port


def run(binaries, media, parts, *, native=None):
    with tempfile.TemporaryDirectory(prefix="n64-vi-step-") as directory:
        home = Path(directory)
        env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(home / "home"),
                   EMUCAP_PORT=str(free_port()))
        for key in ("EMUCAP_M64P_BIN", "EMUCAP_M64P_ROOT", "EMUCAP_N64_RSP_LLE"):
            env.pop(key, None)
        if native is not None:
            env.update(
                EMUCAP_M64P_ROOT=str(native.resolve(strict=True)),
                EMUCAP_M64P_BIN=str(core_binary(binaries, "emucap-mupen64plus")),
            )
        w = Witness(home, env, core_binary(binaries, "emucap-mcp"))
        session = None
        try:
            w.process.initialize()
            session = w.launch_frozen("n64", media, execution_profile="rsp_lle_repeatable")
            step_vi = lambda n: w.call("step", dict(count=n, unit="vertical_interrupts"))
            early = step_vi(1)
            assert early["state"] == "frozen" and early["vi_count"] == 1 and early["frame"] == 0, early
            rendered = w.call("step", dict(count=1, unit="frames"))
            assert rendered["frame"] == 1 and rendered["vi_count"] == 13, rendered
            first = w.call("get_state")
            bp = w.call("set_breakpoint", dict(kind="exec", memory_type="cpu", start=0x800f3930,
                                               end=0x800f3930, pause_on_hit=True))
            hit = step_vi(1)
            assert hit["reason"] == "breakpoint" and hit["completed"] == 0, hit
            assert w.call("get_state")["state"]["pc"] == 0x800f3930
            w.call("clear_breakpoint", dict(id=bp["id"]))
            before = rendered["vi_count"]
            for n in parts:
                stop = step_vi(n)
                assert stop["unit"] == "vertical_interrupts" and stop["count"] == n, stop
                assert stop["vi_before"] == before and stop["vi_count"] == before + n, stop
                assert stop["frame_before"] == stop["frame"] == 1 and stop["state"] == "frozen", stop
                before += n
            end = w.call("get_state")
            assert w.call("get_state") == end
            assert end["rsp_position"] == first["rsp_position"] and end["rsp_position"]["lle_tasks"] == 1
            def point(state):
                last = state["last_dispatch"]
                return dict(vi=state["vi_count"], frame=state["frame"], ordinal=last["ordinal"],
                            tick=last["clock"]["value"], pc=last["pc"], rsp=state["rsp_position"])
            return [point(first), point(end)]
        finally:
            try:
                if session:
                    w.call("stop", dict(launch_id=session["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--native", type=Path, help="Test an installed Mupen64Plus bundle")
    parser.add_argument("--test-rom", type=Path, help="Path to Mupen64Plus m64p_test_rom.v64")
    args = parser.parse_args()
    lock = (ROOT / "adapters/mupen64plus/upstream.lock").read_text()
    version = next(line.split("=", 1)[1] for line in lock.splitlines() if line.startswith("M64P_VERSION="))
    media = ROOT / "adapters/mupen64plus/work" / f"mupen64plus-bundle-src-{version}/test/m64p_test_rom.v64"
    media = (args.test_rom or media).resolve(strict=True)
    split = run(args.bin, media, [1, 7, 24, 32], native=args.native)
    whole = run(args.bin, media, [64], native=args.native)
    assert split == whole and whole[1]["vi"] == 77, (split, whole)
    args.output.write_text(json.dumps(whole, indent=2) + "\n")
