"""Boot an original V810 timer guest through a hash-checked local IPL and check timer wakeups and RETI."""

import argparse
import hashlib
import json
import shutil
import subprocess
from collections import Counter
from pathlib import Path
import struct
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from observation_speed import Witness, free_port  # noqa: E402
from dispatch_window import dispatch_window  # noqa: E402
from host_identity import host_environment, verify_launch  # noqa: E402

RAM = 0x14000
LOADER_SHA = "46310df4b4b43d1d35d15436df3fc55e98afff2c1300a5e87de09058fc011b2f"
VECTOR = 0xFFFFFE80


def program(masked):
    code = bytearray()

    def op(n, reg1=0, reg2=0, ext=None):
        code.extend(struct.pack("<H", (n << 10) | (reg2 << 5) | reg1))
        if ext is not None:
            code.extend(struct.pack("<H", ext & 0xFFFF))

    def imm(reg, value):
        op(0x2C, 0, reg, value)

    def out(port, value):
        imm(4, value)
        op(0x3D, 0, 4, port)

    op(0x2F, 0, 3, 1)
    op(0x2C, 3, 3, 0x4000)
    imm(2, 0x51F0)
    op(0x37, 3, 2, 0)
    op(0x37, 3, 0, 4)
    out(0xE40, 0x7F)
    out(0xEC0, 0)
    # The level-8 BIOS vector jumps to the four-byte RAM hook at 0x7fdc.
    imm(4, 0x1809)  # JMP [r9]
    op(0x35, 0, 4, 0x7FDC)
    link = len(code) + 4
    op(0x2B, ext=4)
    patch = len(code) + 2
    op(0x28, 31, 9, 0)
    out(0xF00, 0)
    out(0xF80, 48000)
    out(0xE40, 0x7F if masked else 0x3F)
    out(0xF00, 3)
    op(0x1C, 5, 0)  # LDSR r0, PSW
    halt = len(code)
    op(0x1A)
    code.extend(struct.pack("<H", 0x8BFE))  # BR -2
    handler = len(code)
    struct.pack_into("<H", code, patch, handler - link)
    op(0x39, 0, 5, 0xF00)  # Capture asserted timer status before acknowledging it.
    op(0x37, 3, 5, 8)
    out(0xF00, 3)
    op(0x33, 3, 5, 4)
    op(0x11, 1, 5)
    op(0x37, 3, 5, 4)
    op(0x1D, 0, 5)  # STSR EIPC, r5
    op(0x37, 3, 5, 12)
    op(0x19)
    return bytes(code), halt, handler


def cpu_rows(bundle):
    for segment in sorted((bundle / "events").glob("*.ndjson")):
        with segment.open() as file:
            for event in map(json.loads, file):
                if event["class"] == "pcfx_cpu_instruction":
                    yield event["payload"], event["clock"]["tick"]


def verify_services(stream, code, halt, handler, before, after, flags, ret, masked):
    if masked:
        assert not stream and before == after == flags == ret == 0
        return []
    base = 0x10000
    assert ret == base + halt + 2 and flags == 7
    expected = (
        [VECTOR, 0x7FDC]
        + [base + handler + offset for offset in (0, 4, 8, 12, 16, 20, 22, 26, 28, 32)]
        + [ret, ret - 2]
    )
    assert len(stream) == (after - before) * len(expected) and after > before
    ticks = []
    for i in range(0, len(stream), len(expected)):
        group = stream[i : i + len(expected)]
        assert [p["pc"] for p, t in group] == expected
        assert [p["opcode"] for p, t in group[:2]] == [0xA800, 0x1809]
        for p, t in group[2:]:
            off = p["pc"] - base
            assert p["opcode"] == int.from_bytes(code[off : off + 2], "little")
        assert all(p["eipc"] == ret and p["ecr"] & 0xFFFF == 0xFE80 for p, t in group)
        assert all(p["psw"] & 0x4000 for p, t in group[:-2])
        assert group[-2][0]["psw"] == group[-3][0]["eipsw"]
        assert (
            group[3][0]["r5"] == 7
            and group[8][0]["r5"] == before + i // len(expected) + 1
        )
        ticks.append(group[0][1])
    assert all(b - a == 48000 * 15 for a, b in zip(ticks, ticks[1:]))
    return ticks


def make_disc(tmp, loader_track, code):
    track = bytearray(2048 * 300)
    struct.pack_into("<4I", track, 2048 + 32, 2, 1, 0x10000, 0x10000)
    track[4096 : 4096 + len(code)] = code
    with loader_track.open("rb") as source:
        source.seek(225 * 2352 + 16)
        boot = source.read(2048)
    if hashlib.sha256(boot).hexdigest() != LOADER_SHA:
        raise ValueError("unrecognized sector-zero IPL")
    track[:2048] = boot
    (tmp / "track.bin").write_bytes(track)
    (tmp / "audio.bin").write_bytes(bytes(300 * 2352))
    cue = tmp / "fixture.cue"
    cue.write_text(
        'FILE "audio.bin" BINARY\n TRACK 01 AUDIO\n INDEX 01 00:00:00\nFILE "track.bin" BINARY\n TRACK 02 MODE1/2048\n INDEX 01 00:00:00\n'
    )
    return cue, track


def run(a):
    with tempfile.TemporaryDirectory() as path:
        tmp = Path(path)
        code, halt, handler = program(a.masked)
        cue, track = make_disc(tmp, a.loader_track, code)
        bundles = tmp / "bundles"
        bundles.mkdir()
        env = host_environment(
            None,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(tmp / "home"),
            EMUCAP_PCFX_BIOS=str(a.bios),
        )
        w = Witness(tmp, env, a.repo / "target/release/emucap-mcp")
        host = None
        try:
            w.process.initialize()
            host = w.launch_frozen(
                "pcfx", cue, media_members=["audio.bin", "fixture.sbi", "track.bin"]
            )
            verify_launch(host, None)
            if a.entry_only:
                w.call(
                    "set_breakpoint",
                    dict(
                        kind="exec",
                        memory_type="cpu",
                        start=0x10000,
                        end=0x10000,
                        pause_on_hit=True,
                    ),
                )
                for _ in range(8):
                    moved = w.call("step", dict(unit="frames", count=120))
                    if moved.get("reason") == "breakpoint":
                        break
                else:
                    raise RuntimeError("IPL entry breakpoint never hit")
                assert moved["pc"] == 0x10000
                state = w.call("get_state")
                mem = w.call(
                    "read_memory",
                    dict(memory_type="ram", address=0x10000, length=len(code)),
                )
                assert bytes.fromhex(mem["hex"]) == code
                events = w.call("poll_events")
                assert (
                    events["dropped"] == 0
                    and len(events["events"]) == 1
                    and events["events"][0]["pc"] == 0x10000
                )
                report = dict(
                    entry_pc=moved["pc"],
                    frame=moved["frame"],
                    op_halfword=int.from_bytes(code[:2], "little"),
                    observed_clock=state["deterministic_observation"][
                        "processor_clock"
                    ],
                    code_bytes=len(code),
                    track_sha256=hashlib.sha256(track).hexdigest(),
                )
                a.output.write_text(json.dumps(report, indent=2) + "\n")
                return
            reset = None
            if a.reset:
                proof, _, _, first = dispatch_window(
                    w.call,
                    a.repo / "target/release/emucap",
                    bundles,
                    w.call("status"),
                    "reset_release",
                    "pcfx",
                    1,
                )
                row = first[0]["payload"]
                assert row["ordinal"] == 0 and row["pc"] == 0xFFFFFFF0
                assert row["opcode"] == int.from_bytes(
                    a.bios.read_bytes()[-16:-14], "little"
                )
                reset = dict(
                    count=proof["instruction_records"],
                    first_pc=row["pc"],
                    opcode=row["opcode"],
                    tick=first[0]["clock"]["tick"],
                )
                for directory in bundles.iterdir():
                    shutil.rmtree(directory)
            for n in range(8):
                step = w.call(
                    "step",
                    dict(unit="frames", count=119 if n == 0 and a.reset else 120),
                )
                ram = w.call(
                    "read_memory", dict(memory_type="ram", address=RAM, length=16)
                )
                data = bytes.fromhex(ram["hex"])
                magic, before, _, _ = struct.unpack("<4I", data)
                if magic == 0x51F0:
                    break
            else:
                raise RuntimeError(
                    f"guest entry not observed: {ram}, {w.call('get_state')}"
                )
            start = step["frame"]
            next_ord = w.call("get_state")["deterministic_observation"][
                "processor_clock"
            ]["next_dispatch_ordinal"]
            assert start == 960
            index = a.output.parent / (a.output.stem + "-bundles")
            index.mkdir()
            refs = []
            stream = []
            classes = [
                "frame_boundary",
                "pcfx_instruction_fence",
                "pcfx_cpu_instruction",
                "frame_completed",
            ]
            for offset in range(0, a.frames, a.window):
                size = min(a.window, a.frames - offset)
                st = w.call("status")
                r = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=st["capability_revision"],
                        arguments=dict(
                            origin="next_frame_boundary",
                            frames=size,
                            event_classes=classes,
                            limits=dict(
                                max_host_ms=st["recording_capability"]["limits"][
                                    "max_host_ms"
                                ]
                            ),
                            output_root=str(index),
                        ),
                    ),
                )
                assert r["dropped"] == 0 and r["integrity"] == "complete"
                ref = {key: r[key] for key in ("bundle_path", "manifest_sha256")}
                refs.append(ref)
                b = Path(ref["bundle_path"])
                stream.extend(cpu_rows(b))
            ram = w.call("read_memory", dict(memory_type="ram", address=RAM, length=16))
            _, after, flags, ret = struct.unpack("<4I", bytes.fromhex(ram["hex"]))
            ticks = verify_services(
                stream, code, halt, handler, before, after, flags, ret, a.masked
            )
            hits = len(ticks)
            campaign = index / "campaign.jsonl"
            scope = dict(
                origin="next_frame_boundary", f_start=start, f_end=start + a.frames
            )
            campaign.write_text("".join(json.dumps(r) + "\n" for r in [scope, *refs]))
            cli = a.repo / "target/release/emucap"
            receipt = json.loads(
                subprocess.check_output([cli, "verify-instruction-campaign", campaign])
            )
            assert receipt["instruction_records"] == len(stream)
            gaps = Counter(b - a for a, b in zip(ticks, ticks[1:]))
            report = dict(
                masked=a.masked,
                guest_count_before=before,
                guest_count_after=after,
                guest_last_observed_timer_control=flags,
                return_pc=ret,
                vector_dispatches=hits,
                receipt=receipt,
                reset=reset,
                guest_start_ordinal=next_ord,
                vector_tick_deltas=dict(gaps),
                track_sha256=hashlib.sha256(track).hexdigest(),
                host=host["host_build"],
            )
            a.output.write_text(json.dumps(report, indent=2) + "\n")
        finally:
            if host:
                w.call("stop", dict(launch_id=host["launch_id"]))
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--repo", type=Path, required=True)
    p.add_argument("--bios", type=Path, required=True)
    p.add_argument("--loader-track", type=Path, required=True)
    p.add_argument("--entry-only", action="store_true")
    p.add_argument("--reset", action="store_true")
    p.add_argument("--frames", type=int, default=8)
    p.add_argument("--window", type=int, default=8)
    p.add_argument("--masked", action="store_true")
    p.add_argument("--output", type=Path, required=True)
    run(p.parse_args())
