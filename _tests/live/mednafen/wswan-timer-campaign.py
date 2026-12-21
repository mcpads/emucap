#!/usr/bin/env python3
"""Compare independent WonderSwan VBlank timer wakeups from the reset vector."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

fetch = importlib.import_module("wswan-cartridge-fetch")
ROOT = fetch.ROOT


def fixture(path, masked):
    source = Path(__file__).with_name("ws-idle-fixture") / "vblank-timer.asm"
    defines = ["-DMASK_TIMER=1"] if masked else []
    subprocess.run(["nasm", "-f", "bin", *defines, source, "-o", path], check=True)
    rom = bytearray(path.read_bytes())
    assert len(rom) == 128 * 1024
    rom[-2:] = (sum(rom[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(rom)
    return rom


# Every fourth VBlank, the handler acknowledges the source and IRETs to
# the instruction immediately following HLT. These are pre-execution rows.
SERVICE_PATH = (
    0x100,
    0x102,
    0x105,
    0x106,
    0x10A,
    0x10C,
    0x10E,
    0x81,
    0x82,
    0x86,
    0x80,
)


def check_service(e, slot, service_ticks):
    p = e["payload"]
    frame = e["frame"]
    pc = p["pc"]
    assert slot < len(SERVICE_PATH) and pc == 0xF0000 + SERVICE_PATH[slot], e
    n = (frame // 4) & 0xFFFF
    # Distinct handler and foreground counters advance on
    # opposite sides of IRET and wrap as 16-bit guest words.
    assert p["bx"] == (n + (slot >= 3)) & 0xFFFF, e
    assert p["dx"] == (n + (slot >= 8)) & 0xFFFF, e
    assert p["ss"] == 0 and p["cs"] == 0xF000, e
    assert p["sp"] == (0x3FEA if slot < 7 else 0x3FF0), e
    assert bool(p["flags"] & 0x200) == (slot >= 7), e
    if slot in (1, 5):
        assert p["ax"] & 255 == 0x20, e
    if slot == 0:
        service_ticks.append(e["clock"]["tick"])
    elif slot in (6, 7):
        assert e["clock"]["tick"] - service_ticks[-1] == (16 if slot == 6 else 29), e


def campaign(top, total, window, bins, masked=False):
    out = top / ("masked" if masked else str(window))
    out.mkdir()
    path = out / "timer.ws"
    rom = fixture(path, masked)
    w = fetch.Witness(
        out,
        fetch.host_environment(
            None,
            EMUCAP_PORT=str(fetch.free_port()),
            EMUCAP_EMU_HOME=str(out / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        bins / "emucap-mcp",
    )
    handle = None
    index = out / "index.jsonl"
    records = 0
    dispatches = Counter()
    service_ticks = []
    try:
        w.process.initialize()
        handle = w.launch_frozen("wswan", path)
        fetch.verify_launch(handle, None)
        revision = w.call("status")["capability_revision"]
        with index.open("w") as stream:
            print(
                json.dumps(dict(origin="reset_release", f_start=0, f_end=total)),
                file=stream,
            )
            for start in range(0, total, window):
                ref = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=revision,
                        arguments=dict(
                            origin="reset_release"
                            if start == 0
                            else "next_frame_boundary",
                            frames=min(total - start, window),
                            event_classes=[
                                "frame_boundary",
                                fetch.CPU,
                                fetch.FENCE,
                                "frame_completed",
                            ],
                            output_root=str(out),
                        ),
                    ),
                )
                assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
                bundle = Path(ref["bundle_path"])
                fetch.verify_bundle_host(bundle, handle)
                print(
                    json.dumps(
                        dict(
                            bundle_path=str(bundle),
                            manifest_sha256=ref["manifest_sha256"],
                        )
                    ),
                    file=stream,
                )
                for e in fetch.events(bundle):
                    if e["class"] != fetch.CPU:
                        continue
                    p = e["payload"]
                    pc = p["pc"]
                    assert p["ordinal"] == records and (records or pc == 0xFFFF0), e
                    assert p["file_offset"] == pc - 0xE0000 and p["source_kind"] == 1, e
                    assert p["opcode"] == p["raw_byte"] == rom[p["file_offset"]], e
                    frame = e["frame"]
                    assert start <= frame < min(total, start + window)
                    if frame:
                        assert not masked and frame % 4 == 3, e
                        check_service(e, dispatches[frame], service_ticks)
                    records += 1
                    dispatches[frame] += 1
        ram = bytes.fromhex(
            w.call(
                "read_memory", dict(memory_type="physical", address=0x200, length=5)
            )["hex"]
        )
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()
    receipt = json.loads(
        subprocess.check_output([bins / "emucap", "verify-instruction-campaign", index])
    )
    assert receipt["instruction_records"] == records
    count = 0 if masked else total // 4
    expected_frames = range(3, total, 4) if not masked else ()
    assert dispatches == Counter(
        {0: 28 if masked else 27, **{f: len(SERVICE_PATH) for f in expected_frames}}
    )
    expected_word = (count & 0xFFFF).to_bytes(2, "little")
    assert ram == expected_word * 2 + bytes([0x20 if count else 0]), ram.hex()
    if count:
        assert service_ticks[0] == 159008
        assert all(b - a == 162816 for a, b in zip(service_ticks, service_ticks[1:]))
    return (
        index,
        receipt,
        dict(
            services=count,
            zero_dispatch_frames=total - len(dispatches),
            first_service_tick=next(iter(service_ticks), None),
            final_service_tick=service_ticks[-1] if count else None,
            final_ram_hex=ram.hex(),
        ),
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=(120, 240))
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    a = p.parse_args()
    if (
        a.frames < 8
        or min(a.windows) < 1
        or max(a.windows) > a.frames
        or a.windows[0] == a.windows[1]
    ):
        p.error(
            "choose at least eight frames and two distinct positive window sizes within the interval"
        )
    with tempfile.TemporaryDirectory(prefix="emucap-wswan-timer-") as scratch:
        top = Path(scratch)
        bins = a.bin.resolve()
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = [pool.submit(campaign, top, a.frames, n, bins) for n in a.windows]
            runs = [j.result() for j in jobs]
        control = campaign(top, 8, 4, bins, True)
        result = json.loads(
            subprocess.check_output(
                [
                    bins / "emucap",
                    "compare-instruction-campaigns",
                    runs[0][0],
                    runs[1][0],
                ]
            )
        )
        assert runs[0][2] == runs[1][2]
        print(
            json.dumps(
                dict(
                    frames=a.frames,
                    windows=a.windows,
                    comparison=result,
                    masked_records=control[1]["instruction_records"],
                    guest=runs[0][2],
                ),
                indent=2,
            )
        )
