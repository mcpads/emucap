#!/usr/bin/env python3
"""Correlate actual Saturn 68000 dispatch, STOP and SH-2 guest RAM readback."""

import argparse
import json
from pathlib import Path
import sys
import tempfile

from host_identity import host_environment, verify_launch
from saturn_sound_guest import build, OPCODES, SOUND_SSP

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port


def snapshot(w, count=256):
    status = w.call("status")
    s = w.call(
        "debug",
        dict(
            operation="get_trace",
            known_capability_revision=status["capability_revision"],
            arguments=dict(count=count),
        ),
    )["sound_m68k"]
    assert s["format"] == "saturn_sound_m68k_v1" and s["valid"]
    assert s["clock_domain"] == "saturn.sound_m68k_cycle"
    assert s["first_retained"] == max(0, s["next"] - s["capacity"])
    assert s["first_returned"] == max(s["first_retained"], s["next"] - count)
    assert [r["ordinal"] for r in s["rows"]] == list(
        range(s["first_returned"], s["next"])
    )
    ticks = [r["tick"] for r in s["rows"]]
    assert all(a < b for a, b in zip(ticks, ticks[1:]))
    assert not ticks or ticks[-1] <= s["tick"]
    return s


def trial(args, root, enabled, busy, steps):
    root.mkdir()
    fw, cue = build(root, enabled, busy)
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_MEDNAFEN_FIRMWARE=str(root),
        EMUCAP_SATURN_JP_BIOS=str(fw),
    )
    w = Witness(root, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen(
            "saturn", cue, media_members=["field.bin", "field.sbi"]
        )
        verify_launch(launch, args.binary)
        initial = snapshot(w)
        assert initial["next"] == 0
        for n in steps:
            w.call("step", dict(unit="frames", count=n))
        final = snapshot(w)
        assert final["enabled"] == enabled
        expected_count = 604 if busy else 4 if enabled else 0
        assert final["next"] == expected_count, final
        assert snapshot(w, 2)["rows"] == final["rows"][-2:]
        if enabled:
            assert final["stopped"]
        if enabled and not busy:
            assert [(r["pc"], r["opcode"]) for r in final["rows"]] == OPCODES
            assert [r["d"][0] for r in final["rows"][1:]] == [7, 8, 8]
            for r in final["rows"]:
                assert len(r["d"]) == len(r["a"]) == 8
                assert r["sr"] & 0x2700 == 0x2700
                assert r["a"][7] == r["ssp"] == SOUND_SSP
        ram = w.call(
            "read_memory", dict(memory_type="workramh", address=0x1060, length=4)
        )["hex"]
        assert int(ram, 16) == (300 if busy else 8 if enabled else 0), ram
        save = root / "sound.mcs"
        w.call("save_state", dict(path=str(save)))
        assert snapshot(w) == final
        w.call("step", dict(unit="frames", count=1))
        idle = snapshot(w)
        assert idle["next"] == final["next"] and idle["tick"] > final["tick"]
        w.call("load_state", dict(path=str(save)))
        restored = snapshot(w)
        assert restored["epoch"] != final["epoch"] and restored["next"] == 0
        assert (
            restored["enabled"] == enabled and restored["stopped"] == final["stopped"]
        )
        w.call("step", dict(unit="frames", count=1))
        resumed = snapshot(w)
        assert (
            resumed["next"] == 0
            and resumed["tick"] - restored["tick"] == idle["tick"] - final["tick"]
        )
        return dict(
            restored_idle_delta=resumed["tick"] - restored["tick"],
            host=launch["host_build"],
            ram=ram,
            next=final["next"],
            first_retained=final["first_retained"],
            enabled=final["enabled"],
            stopped=final["stopped"],
            tick=final["tick"],
            idle_tick=idle["tick"],
            rows=[] if busy else final["rows"],
        )
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def main():
    p = argparse.ArgumentParser()
    for key in ("repo", "bin", "binary", "output"):
        p.add_argument("--" + key, type=Path, required=key != "binary")
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        a = trial(args, root / "whole", True, False, [3])
        b = trial(args, root / "split", True, False, [1, 2])
        assert a == b
        off = trial(args, root / "off", False, False, [3])
        overflow = trial(args, root / "overflow", True, True, [3])
        args.output.write_text(
            json.dumps(dict(whole=a, split=b, off=off, overflow=overflow), indent=2)
            + "\n"
        )


if __name__ == "__main__":
    main()
