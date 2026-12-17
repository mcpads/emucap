#!/usr/bin/env python3
"""Exercise cold RTC/RAM/IA32 state, guest BIOS clock writes, NP21 sync, reset and state compatibility."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
from processor_clock import ROOT, Witness, fixture, free_port


def observe(w):
    return w.call("status")["fixed_calendar"]


def cold(w):
    cpu = w.call("get_state")["state"]
    assert cpu["cpu.pc"] == 0xFFFF0
    # All cold RAM and text/three digital GVRAM planes exposed by the debugger's native peek.
    chunks = []
    for base, end in ((0, 0xA4000), (0xA8000, 0xC0000)):
        chunks.extend(
            dict(memory_type="physical", address=a, length=0x4000) for a in range(base, end, 0x4000)
        )
    digest = hashlib.sha256()
    for start in range(0, len(chunks), 4):
        packet = w.call("read_memory_batch", {"ranges": chunks[start : start + 4]})
        assert packet["boundary"]["clocks"][0]["value"] == 0
        for r in packet["reads"]:
            digest.update(bytes.fromhex(r["hex"]))
    return dict(cpu=cpu, physical_bytes=0xA4000 + 0x18000, physical_sha256=digest.hexdigest(), rtc=observe(w))


def exercise(args, directory, disk, fw, fixed, foreign=None):
    directory.mkdir()
    # Ensure a default managed request scrubs a fixed-mode environment inherited by MCP.
    env = dict(
        os.environ,
        EMUCAP_NP2KAI_RTC_MODE="fixed",
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(directory / "home"),
        EMUCAP_NP2KAI_FIRMWARE=str(fw),
    )
    if args.core:
        env.update(EMUCAP_NP2KAI_CORE=str(args.core), EMUCAP_NP2KAI_BUILD_INFO=str(args.build_info))
    w = Witness(directory, env)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call(
            "launch",
            dict(
                system="pc98",
                pc98_backend="np2kai",
                content_path=str(disk),
                display=False,
                sound=False,
                start_frozen=True,
                **({"execution_profile": "repeatable"} if fixed else {}),
            ),
        )
        status = w.call("status")
        cap = status["recording_capability"]
        if foreign:
            denied = w.call("load_state", {"path": str(foreign)}, error=True)
            assert "identity" in json.dumps(denied).lower(), denied
        if not fixed:
            assert "fixed_calendar" not in status and "repeatability" not in cap
            refusal = w.call("debug", {
                "operation": "record_window",
                "known_capability_revision": status["capability_revision"],
                "arguments": {
                    "require_repeatable": True,
                    "origin": "next_frame_boundary",
                    "frames": 1,
                    "event_classes": ["frame_boundary", "pc98_np2kai_ia32_instruction", "pc98_np2kai_ia32_instruction_fence"],
                    "output_root": str(directory),
                },
            }, error=True)
            assert "does not advertise repeatable recording" in json.dumps(refusal), refusal
            w.call("get_state")
            save = directory / "host.state"
            w.call("save_state", {"path": str(save)})
            return dict(state=str(save), cross_mode_refused=bool(foreign))
        start = cold(w)
        rtc = start["rtc"]
        assert (rtc["year"], rtc["month"], rtc["weekday"], rtc["day"], rtc["second"], rtc["phase_564"]) == (
            2000,
            1,
            6,
            1,
            0,
            0,
        )
        assert rtc["conditions_sha256"] == cap["repeatability"]["conditions_sha256"]
        assert launch["runtime_instance"]["execution_profile"]["id"] == cap["repeatability"]["profile"]
        w.speed({"mode": "unlimited"})

        def step(n):
            w.call("step", {"unit": "frames", "count": n})

        def read(address, n):
            return bytes.fromhex(
                w.call("read_memory", {"memory_type": "ram", "address": address, "length": n})["hex"]
            )

        def write(address, data):
            w.call("write_memory", {"memory_type": "ram", "address": address, "hex": data.hex()})

        step(56)
        before = observe(w)
        assert before["second"] == 0 and before["phase_564"] == 560, before
        step(1)
        after = observe(w)
        assert after["second"] == 1 and after["phase_564"] == 6, after
        step(530)
        assert read(0x28032, 1) == b"\x7a"
        boot_bcd = read(0x28000, 6)
        assert boot_bcd[:5] == bytes.fromhex("0016010000"), boot_bcd
        # Guest writes Monday 2000-02-28 23:59:58. Confirm the BCD and NP21 sync in the same guest iteration.
        date = bytes.fromhex("002128235958")
        write(0x28010, date)
        write(0x28030, b"\x01")
        step(1)
        assert read(0x28033, 1) == b"0"  # Guest cannot enable host-timed async CPU on this profile.
        assert read(0x28020, 6) == date
        hr = int.from_bytes(read(0x28028, 4), "little")
        assert hr == 0x400000 + 32 * (23 * 3600 + 59 * 60 + 58), hr
        step(80)
        saved = observe(w)
        state = directory / "fixed.state"
        w.call("save_state", {"path": str(state)})
        step(45)
        leap = observe(w)
        assert [leap[k] for k in ("year", "month", "day", "weekday", "hour", "minute", "second")] == [
            2000,
            2,
            29,
            2,
            0,
            0,
            0,
        ], leap
        w.call("load_state", {"path": str(state)})
        assert observe(w) == saved
        step(45)
        assert observe(w) == leap
        w.call("reset")
        assert observe(w) == start["rtc"]
        return dict(
            cold=start,
            first_second=after,
            boot_bcd=boot_bcd.hex(),
            np21_sync=hr,
            guest_saved=saved,
            leap=leap,
            state=str(state),
            cross_mode_refused=bool(foreign),
        )
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--core", type=Path)
    p.add_argument("--build-info", type=Path)
    args = p.parse_args()
    for k, v in vars(args).items():
        if isinstance(v, Path):
            setattr(args, k, v.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    disk, fw = fixture(args.output)
    guest = args.output / "calendar.bin"
    subprocess.run(
        ["nasm", "-f", "bin", ROOT / "adapters/np2kai/tests/fixed-calendar.asm", "-o", guest], check=True
    )
    with disk.open("r+b") as d:
        d.seek(4096)
        d.write(guest.read_bytes())
    a = exercise(args, args.output / "fixed-1", disk, fw, True)
    h = exercise(args, args.output / "host", disk, fw, False, Path(a["state"]))
    b = exercise(args, args.output / "fixed-2", disk, fw, True, Path(h["state"]))
    for k in ("cold", "first_second", "boot_bcd", "np21_sync", "guest_saved", "leap"):
        assert a[k] == b[k], k
    (args.output / "result.json").write_text(json.dumps(dict(first=a, default=h, second=b), indent=2) + "\n")


if __name__ == "__main__":
    main()
