#!/usr/bin/env python3
"""Verify continuous dual-CPU execution and frame-driven APUIO messages from SNES reset."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from campaign_resources import ResourceSamples
from snes_spc_fixture import build_port_fixture

joint = importlib.import_module("snes-joint-bus")
index_of = importlib.import_module("snes-poll-campaign").write_index


def guest(d):
    # Echo new 65816 sequence numbers from SPC input port 0 to output port 1.
    # A batch of real DIV YA,X instructions limits busy polling and gives the
    # 65816 a complete frame to consume the echo before issuing the next number.
    code = bytearray.fromhex("cd11 e4f4 6420 f006 c420 c4f5 ab21") + bytes([0x9E]) * 48
    code += bytes((0x2F, (2 - len(code) - 2) & 255))
    main_loop = """  stz $00
  stz $01
  lda #$80
  sta $4200
Loop:
  wai
  bra Loop
Nmi:
  lda $4210
  lda $2141
  sta $01
  inc $00
  lda $00
  sta $2140
  rti"""
    build_port_fixture(d, code, main_loop, "Nmi")
    return d / "fixture.sfc"


def checked_manifest(a, run, launch_id, start, window, seconds, ref, failed):
    # Keep a diagnostic for both a rejected publication and a published but
    # incomplete trace. The temporary campaign disappears on either failure.
    if failed:
        detail = dict(
            max_host_ms=a.max_host_ms,
            error=ref.get("error", {"message": "missing recording result"}),
        )
    else:
        raw = (Path(ref["bundle_path"]) / "manifest.json").read_bytes()
        assert hashlib.sha256(raw).hexdigest() == ref["manifest_sha256"]
        manifest = json.loads(raw)
        budget = manifest["request"]["limits"]["max_host_ms"]
        assert a.max_host_ms is None or budget == a.max_host_ms
        assert manifest["runtime"]["launch_id"] == launch_id
        if ref["integrity"] == "complete" and not ref["dropped"]:
            return manifest
        detail = dict(
            max_host_ms=budget,
            terminal=manifest["terminal"],
            counters=manifest["counters"],
            cleanup=manifest["cleanup"],
            manifest_sha256=ref["manifest_sha256"],
        )
    failure = dict(
        run=run,
        launch_id=launch_id,
        completed=start,
        requested=window,
        seconds=seconds,
        **detail,
    )
    write_report(a.output.with_suffix(f".{run}.failed.json"), failure)
    raise AssertionError(failure)


def record(a, root, rom, window, *, display=False):
    root.mkdir()
    env = dict(
        os.environ,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_BROKER="0",
        EMUCAP_SESSION_ID=uuid.uuid4().hex,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_EMU_HOME=str(root / "home"),
    )
    env.pop("MESEN_BIN", None)
    w = Witness(root, env, a.bin / "emucap-mcp")
    samples = ResourceSamples(root, a.sample_every)
    window_seconds = []
    refs = []
    counts = [0] * 6
    semantics = hashlib.sha256()
    traffic = hashlib.sha256()
    per_frame = hashlib.sha256()
    first = None
    prev = None
    last_tx = None
    last_echo = None
    spc_seen = None
    first_m1 = {}
    divs = 0
    waits = 0
    acks = 0
    consumed = 0
    try:
        w.process.initialize()
        build = w.call("bootstrap")["server_build"]
        if a.expected_build:
            assert build == a.expected_build, build
        request = dict(system="snes", content_path=str(rom.resolve()))
        plan = w.call("launch_plan", request)
        assert plan["ready_to_launch"] and plan["adapter"] == "mesen2"
        h = w.call(
            "launch",
            dict(request, display=display, sound=False, execution_profile="repeatable"),
        )
        assert h.get("launched") and h.get("connected"), h
        try:
            status = w.call("status")
            assert status["server_build"] == status["emulator_build"] == build
            assert (
                status["launch_start"]["headless"] is (not display)
                and h["display"] is display
            )
            assert (
                status["state"] == "frozen"
                and status["runtime_instance"]["launch_id"] == h["launch_id"]
            )
            limits = status["recording_capability"]["limits"]
            if a.max_host_ms is not None:
                assert (
                    limits["progress_interval_ms"]
                    < a.max_host_ms
                    <= limits["max_host_ms"]
                ), limits
            profile = status["recording_capability"]["repeatability"]
            assert (
                profile["profile"]
                == h["execution_profile"]["id"]
                == "mesen_snes_repeatable"
            )
            assert (
                profile["conditions_sha256"]
                == h["execution_profile"]["conditions_sha256"]
            )
            rev = status["capability_revision"]
            samples.observe(w, h, 0, refs)
            for start in range(0, a.frames, window):
                origin = "reset_release" if not start else "next_frame_boundary"
                arguments = dict(
                    origin=origin,
                    frames=window,
                    event_classes=joint.CLASSES,
                    output_root=str(root),
                )
                if a.max_host_ms:
                    arguments["limits"] = dict(max_host_ms=a.max_host_ms)
                ref, failed = w.call_result(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=rev,
                        arguments=arguments,
                    ),
                )
                window_seconds.append(round(w.seconds(), 3))
                manifest = checked_manifest(
                    a,
                    root.name,
                    h["launch_id"],
                    start,
                    window,
                    window_seconds[-1],
                    ref,
                    failed,
                )
                path = Path(ref["bundle_path"])
                budget = manifest["request"]["limits"]["max_host_ms"]
                scope = manifest["scope"]
                runtime = manifest["runtime"]
                assert runtime["server_build"] == runtime["adapter_build"] == build
                assert (
                    runtime["runtime_components_sha256"]
                    == h["host_build"]["runtime_components_sha256"]
                )
                assert runtime["execution_profile"] == h["execution_profile"]
                if not refs:
                    first_frame = scope["f_start"]
                expected = first_frame + start
                assert (scope["f_start"], scope["f_end"]) == (
                    expected,
                    expected + window,
                ), (start, scope)
                report = json.loads(
                    subprocess.check_output(
                        [
                            a.bin / "emucap",
                            "verify-snes-joint-bus",
                            path,
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                assert len(report["frames"]) == window
                for i, frame in enumerate(report["frames"]):
                    assert frame["frame"] == expected + i
                    lo, hi = frame["opening"], frame["closing"]
                    if first is None:
                        first = lo
                    if prev is not None:
                        assert lo == prev, (prev, lo)
                    assert (
                        hi["master"] > lo["master"]
                        and hi["spc_cycle"] > lo["spc_cycle"]
                    )
                    prev = hi
                    n = frame["counts_by_kind"]
                    counts = [x + y for x, y in zip(counts, n, strict=True)]
                    if start + i >= 4:
                        assert min(n) > 0 and n[2:4] == [1, 1], (start + i, n)
                    per_frame.update(b"".join(x.to_bytes(8, "little") for x in n))
                for f in sorted((path / "events").glob("*.ndjson")):
                    with f.open("rb") as stream:
                        for line in stream:
                            e = json.loads(line)
                            if e["class"] != joint.CLASSES[1]:
                                continue
                            block = bytes.fromhex(e["payload"]["data"])
                            for off in range(0, len(block), 52):
                                row = block[off : off + 52]
                                semantics.update(row[16:])
                                if row[46] < 2:
                                    if row[46] not in first_m1:
                                        first_m1[row[46]] = (
                                            int.from_bytes(row[32:36], "little"),
                                            row[47],
                                        )
                                    if (
                                        row[46] == 1
                                        and 0x400
                                        <= int.from_bytes(row[32:36], "little")
                                        < 0x440
                                        and row[47] == 0x9E
                                    ):
                                        divs += 1
                                    if row[46] == 0 and row[47] == 0xCB:
                                        waits += 1
                                    continue
                                kind = row[46]
                                value = row[47]
                                addr = int.from_bytes(row[32:36], "little") % 4
                                traffic.update(row[16:])
                                if e["frame"] >= first_frame + 4:
                                    if kind == 3 and addr == 0:
                                        if last_tx is not None:
                                            assert value == (last_tx + 1) & 255, (
                                                last_tx,
                                                value,
                                            )
                                        last_tx = value
                                    elif kind == 4 and addr == 0:
                                        spc_seen = value
                                    elif kind == 5 and addr == 1:
                                        if spc_seen is not None:
                                            assert spc_seen == value, (spc_seen, value)
                                        if last_tx is not None:
                                            assert last_tx == value, (last_tx, value)
                                        last_echo = value
                                        acks += 1
                                    elif (
                                        kind == 2
                                        and addr == 1
                                        and last_echo is not None
                                    ):
                                        assert value == last_echo, (last_echo, value)
                                        consumed += 1
                refs.append(
                    dict(ref, origin=origin, f_start=expected, f_end=expected + window)
                )
                samples.observe(w, h, start + window, refs)
            ram = bytes.fromhex(
                w.call(
                    "read_memory", dict(memory_type="snesWorkRam", address=0, length=2)
                )["hex"]
            )
            assert ram == bytes((last_tx, (last_tx - 1) & 255)), (ram, last_tx)
        finally:
            stopped = w.call("stop", dict(launch_id=h["launch_id"]))
            assert stopped["stopped"] and stopped["launch_id"] == h["launch_id"]
            assert stopped["runtime_instance"]["process_state"] == "exited"
    finally:
        w.process.close()
    idx = index_of(root / "campaign.ndjson", refs)
    receipt = json.loads(
        subprocess.check_output([a.bin / "emucap", "verify-instruction-campaign", idx])
    )
    assert (
        waits >= a.frames - 1
        and divs > a.frames
        and min(acks, consumed) >= a.frames - 6
    )
    assert first_m1 == {0: (0x8000, 0x78), 1: (0xFFC0, 0xCD)}, first_m1
    assert receipt["instruction_records"] == sum(counts[:2])
    assert receipt["f_end"] - receipt["f_start"] == a.frames
    assert (
        receipt["snes_joint"]["start"] == first and receipt["snes_joint"]["end"] == prev
    )
    assert receipt["runtime"] == runtime and receipt["windows"] == len(refs)
    return idx, dict(
        headless=not display,
        stopped=stopped["runtime_instance"]["process_state"],
        samples=samples.rows,
        window_seconds=window_seconds,
        max_host_ms=budget,
        receipt=receipt,
        runtime=runtime,
        first=first,
        last=prev,
        counts=counts,
        echoes=acks,
        consumed_echoes=consumed,
        first_m1=first_m1,
        trace_bytes=sum(ref["bytes"] for ref in refs),
        wai=waits,
        spc_div=divs,
        guest_ram=ram.hex(),
        ordered_sha256=semantics.hexdigest(),
        port_sha256=traffic.hexdigest(),
        frame_count_sha256=per_frame.hexdigest(),
    )


def compare_runs(binary, left, right):
    first, x = left
    second, y = right
    assert x["runtime"]["launch_id"] != y["runtime"]["launch_id"]
    for key in (
        "first",
        "last",
        "counts",
        "ordered_sha256",
        "port_sha256",
        "frame_count_sha256",
        "echoes",
        "consumed_echoes",
        "guest_ram",
        "wai",
        "spc_div",
    ):
        assert x[key] == y[key], key
    comparison = json.loads(
        subprocess.check_output(
            [binary, "compare-instruction-campaigns", first, second]
        )
    )
    assert comparison["first"] == x["receipt"] and comparison["second"] == y["receipt"]
    return comparison


def write_report(path, result):
    with path.open("x") as output:
        json.dump(result, output, indent=2)
        output.write("\n")


def main():
    if not __debug__:
        raise SystemExit("Enable Python assertions to run the witness")
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--windows", type=int, nargs=2, default=(24, 40))
    p.add_argument(
        "--sample-every",
        type=int,
        default=0,
        help="completed frames between resource samples",
    )
    p.add_argument(
        "--max-host-ms",
        type=int,
        help="override the default host time budget for each window",
    )
    p.add_argument(
        "--compare-gui", action="store_true", help="also run a third, visible control"
    )
    p.add_argument("--expected-build")
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    if (
        a.frames < 8
        or min(a.windows) < 1
        or any(a.frames % n for n in a.windows)
        or len(set(a.windows)) != 2
    ):
        p.error("two distinct divisors of at least eight frames required")
    if a.sample_every and (
        a.sample_every < 0
        or a.frames % a.sample_every
        or any(a.sample_every % n for n in a.windows)
    ):
        p.error("--sample-every must divide --frames and be a multiple of both windows")
    if a.max_host_ms is not None and a.max_host_ms <= 0:
        p.error("--max-host-ms must be positive")
    headless_report = a.output.with_suffix(".headless.json")
    reports = [
        a.output,
        *(a.output.with_suffix(f".{n}.failed.json") for n in a.windows),
    ]
    if a.compare_gui:
        reports.extend([headless_report, a.output.with_suffix(".gui.failed.json")])
    if not a.output.parent.is_dir() or any(path.exists() for path in reports):
        p.error("choose a fresh output path in an existing directory")
    with tempfile.TemporaryDirectory(prefix="snes-joint-long-") as tmp:
        d = Path(tmp).resolve()
        rom = guest(d)
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = [pool.submit(record, a, d / str(n), rom, n) for n in a.windows]
            pairs = [j.result() for j in jobs]
        result = dict(
            frames=a.frames,
            partitions=a.windows,
            runs=[run for _, run in pairs],
            comparison=compare_runs(a.bin / "emucap", *pairs),
        )
        if a.compare_gui:
            # Keep the verified pair even if the visible control fails or is interrupted.
            write_report(headless_report, result)
            gui = record(a, d / "gui", rom, a.windows[1], display=True)
            assert gui[1]["runtime"]["launch_id"] != pairs[1][1]["runtime"]["launch_id"]
            result["gui"] = gui[1]
            result["gui_comparison"] = compare_runs(a.bin / "emucap", pairs[0], gui)
            assert (
                result["gui_comparison"]["dispatch_sha256"]
                == result["comparison"]["dispatch_sha256"]
            )
        write_report(a.output, result)


if __name__ == "__main__":
    main()
