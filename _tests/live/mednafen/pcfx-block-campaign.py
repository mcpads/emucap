"""Compare every V810 cell with the legacy row and stream complete cold campaigns."""

import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
from time import monotonic

from host_identity import host_environment, verify_launch
from pcfx_block_negative import resealed

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
campaign_stream = importlib.import_module("campaign_stream")
speed = importlib.import_module("observation_speed")

fixture = runpy.run_path(str(HERE / "pcfx-timer-boot.py"))
RAW = "pcfx_cpu_instruction"
BLOCK = "pcfx_v810_instruction_block"
KEYS = [
    "pc",
    "opcode",
    "accurate",
    *(f"r{i}" for i in range(32)),
    "eipc",
    "eipsw",
    "fepc",
    "fepsw",
    "ecr",
    "psw",
    "pir",
    "tkcw",
    "chcw",
    "addtre",
]
ROW = struct.Struct("<QQQ45I")


def block_rows(buf):
    magic, width, rows, ordinal, tick = struct.unpack_from("<4sHHQQ", buf)
    assert magic == b"EIB1" and width == 45
    cells = list(struct.unpack_from("<45I", buf, 24))
    it = iter(buf[204:])

    def var():
        n = 0
        for shift in range(0, 70, 7):
            b = next(it)
            n |= (b & 127) << shift
            if b < 128:
                return n
        raise ValueError("invalid EIB1 integer")

    for i in range(rows):
        if i:
            tick += var()
            j = 0
            for _ in range(var()):
                j += var()
                cells[j] ^= var()
                j += 1
        yield ordinal + i, tick, cells
    assert next(it, None) is None


def scan(path, class_id, accurate, reset_opcode):
    digest = hashlib.sha256()
    rows = 0
    for seg in sorted((path / "events").glob("*.ndjson")):
        with seg.open() as f:
            for line in f:
                event = json.loads(line)
                if event["class"] != class_id:
                    continue
                p = event["payload"]
                if class_id == RAW:
                    samples = [
                        (p["ordinal"], event["clock"]["tick"], [p[k] for k in KEYS])
                    ]
                else:
                    samples = block_rows(bytes.fromhex(p["block_hex"]))
                for ordinal, tick, cells in samples:
                    assert cells[2] == accurate
                    if rows == 0:
                        assert ordinal == tick == 0 and cells[:2] == [
                            0xFFFFFFF0,
                            reset_opcode,
                        ]
                    digest.update(ROW.pack(event["frame"], ordinal, tick, *cells))
                    rows += 1
    return [rows, digest.hexdigest()]


@contextmanager
def launched(a, out, cue):
    out.mkdir()
    env = host_environment(
        a.native,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(speed.free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PCFX_BIOS=str(a.bios),
    )
    w = speed.Witness(out, env, a.bin / "emucap-mcp")
    try:
        w.process.initialize()
        host = w.launch_frozen("pcfx", cue, media_members=a.members)
        try:
            verify_launch(host, a.native)
            yield w
        finally:
            w.call("stop", dict(launch_id=host["launch_id"]))
    finally:
        w.process.close()


def capture(w, folder, cl, start, size):
    st = w.call("status")
    assert cl in {c["id"] for c in st["recording_capability"]["event_classes"]}
    result = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=st["capability_revision"],
            arguments=dict(
                origin="reset_release" if start == 0 else "next_frame_boundary",
                frames=size,
                event_classes=[
                    "frame_boundary",
                    cl,
                    "pcfx_instruction_fence",
                    "frame_completed",
                ],
                output_root=str(folder),
            ),
        ),
    )
    assert result["integrity"] == "complete" and result["dropped"] == 0
    return result


def pilot(a, root, cue):
    metrics = {}
    reference = root / "reference"
    with launched(a, reference, cue) as w:
        other = capture(w, reference, BLOCK, 0, 1)
    for cl in (RAW, BLOCK):
        target = root / cl
        with launched(a, target, cue) as w:
            before = monotonic()
            r = capture(w, target, cl, 0, 1)
            captured = monotonic()
            receipt = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        r["bundle_path"],
                        "--manifest-sha256",
                        r["manifest_sha256"],
                    ]
                )
            )
            verified = monotonic()
            rows, digest = scan(
                Path(r["bundle_path"]),
                cl,
                a.accurate,
                int.from_bytes(a.bios.read_bytes()[-16:-14], "little"),
            )
            assert rows == receipt["instruction_records"]
            metrics[cl] = dict(
                rows=rows,
                digest=digest,
                bytes=r["bytes"],
                capture_s=captured - before,
                verify_s=verified - captured,
            )
            if cl == BLOCK:
                metrics[cl]["negative"] = {
                    k: resealed(a.bin / "emucap", r, target, k, other)
                    for k in (
                        "empty-reset",
                        "drop-middle",
                        "header-tick",
                        "odd-pc",
                        "zero-register",
                        "changed-r31",
                    )
                }
            shutil.rmtree(r["bundle_path"])
    shutil.rmtree(other["bundle_path"])
    assert metrics[RAW]["digest"] == metrics[BLOCK]["digest"]
    return metrics


def guest_rows(bundle, rows):
    # Search for the actual entry dispatch; the Rust verifier expands all BIOS rows.
    for segment in sorted((bundle / "events").glob("*.ndjson")):
        with segment.open("rb") as source:
            for line in source:
                if b'"pcfx_v810_instruction_block"' not in line:
                    continue
                e = json.loads(line)
                p = e["payload"]
                if e["frame"] < 875:
                    continue
                for ordinal, tick, cells in block_rows(bytes.fromhex(p["block_hex"])):
                    if not rows and cells[0] != 0x10000:
                        continue
                    state = dict(zip(KEYS, cells))
                    state["ordinal"] = ordinal
                    rows.append((state, tick))


def check_guest(guest, rows):
    magic, count, flags, ret = guest
    assert magic == 0x51F0 and count > 0
    code, halt, handler = fixture["program"](False)
    assert rows and rows[0][0]["pc"] == 0x10000, ("entry", len(rows))
    first_halt = next(
        i for i, (row, _) in enumerate(rows) if row["pc"] == 0x10000 + halt
    )
    for row, tick in rows[: first_halt + 1]:
        offset = row["pc"] - 0x10000
        assert 0 <= offset < len(code) and row["opcode"] == int.from_bytes(
            code[offset : offset + 2], "little"
        )
    ticks = fixture["verify_services"](
        rows[first_halt + 1 :], code, halt, handler, 0, count, flags, ret, False
    )
    return dict(
        first_entry_pc=rows[0][0]["pc"],
        first_entry_ordinal=rows[0][0]["ordinal"],
        first_entry_tick=rows[0][1],
        services=len(ticks),
        first_irq_tick=ticks[0],
        last_irq_tick=ticks[-1],
        period=48000 * 15,
    )


def long(a, root, cue):
    cli = a.bin / "emucap"
    summaries = []
    with campaign_stream.compare(cli) as verifier:
        for arm, window in enumerate(a.windows, 1):
            target = root / f"cold-{arm}"
            with launched(a, target, cue) as w:
                campaign_stream.begin(verifier, "reset_release", 0, a.frames)
                trace = []
                peak = 0
                before = monotonic()
                for window_id, start in enumerate(range(0, a.frames, window), 1):
                    n = min(window, a.frames - start)
                    r = capture(w, target, BLOCK, start, n)
                    peak = max(peak, r["bytes"])
                    if start + n > 875:
                        guest_rows(Path(r["bundle_path"]), trace)
                    campaign_stream.release_window(
                        verifier, r, target, arm, window_id, start + n
                    )
                guest = struct.unpack(
                    "<4I",
                    bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(memory_type="ram", address=fixture["RAM"], length=16),
                        )["hex"]
                    ),
                )
                service = check_guest(guest, trace) if a.frames >= 960 else None
                summaries.append(
                    dict(
                        peak_bytes=peak,
                        elapsed_s=monotonic() - before,
                        guest=guest,
                        service=service,
                    )
                )
        proof = campaign_stream.finish(verifier)
    assert summaries[0]["guest"] == summaries[1]["guest"]
    if a.frames >= 960:
        marker, count, flags, ret = summaries[0]["guest"]
        assert marker == 0x51F0 and count > 0 and flags == 7 and ret == 0x10058
    return dict(summaries=summaries, comparison=proof)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument(
        "--native", type=Path, help="explicit candidate, omit for managed discovery"
    )
    for k in ("repo", "bin", "bios", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--loader-track", type=Path)
    p.add_argument("--accurate", action="store_true")
    p.add_argument("--pilot", action="store_true")
    p.add_argument("--frames", type=int, default=4)
    p.add_argument("--windows", nargs=2, type=int, default=(2, 3))
    a = p.parse_args()
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        if a.accurate:
            if not a.pilot:
                p.error("--accurate requires --pilot")
            make = runpy.run_path(str(HERE / "pcfx-instruction-recording.py"))[
                "write_disc"
            ]
            cue, a.members = make(root, True)
        else:
            if a.loader_track is None:
                p.error("--loader-track is required for the timer guest")
            cue, _ = fixture["make_disc"](
                root, a.loader_track, fixture["program"](False)[0]
            )
            a.members = ["audio.bin", "fixture.sbi", "track.bin"]
        report = pilot(a, root, cue) if a.pilot else long(a, root, cue)
        a.output.write_text(json.dumps(report, indent=2) + "\n")
