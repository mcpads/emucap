#!/usr/bin/env python3
"""Compare real master SH-2 execution immediately after a frame save and independent restores."""

import argparse
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import struct
import sys
import tempfile

from host_identity import file_digest, host_environment, verify_launch
from state_sections import StateSections

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port


@contextmanager
def launch(args, work, *, import_root=None):
    work.mkdir()
    # Each session has its own home. The witness shares saves between those
    # sessions inside its fresh scratch directory. Keep explicit user roots.
    scratch = work.parent.absolute()
    env = host_environment(
        args.binary,
        import_root=import_root or scratch,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(work / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(args.bios.parent),
    )
    env.setdefault("EMUCAP_EXPORT_ROOT", str(scratch))
    w = Witness(work, env, args.bin / "emucap-mcp")
    try:
        w.process.initialize()
        info = w.launch_frozen("saturn", args.cue, media_members=args.member)
        verify_launch(info, args.binary)
        try:
            yield w, info
        finally:
            w.call("stop", dict(launch_id=info["launch_id"]))
    finally:
        w.process.close()


def frame(w):
    assert w.call("step", dict(unit="frames", count=1))["status"] == "completed"


def next_master(w, key):
    for fields in range(1, 9):
        frame(w)
        state = w.call("get_state")
        if key in state:
            return fields, state[key]
    raise AssertionError("no master dispatch in eight fields")


def graph_hash(a):
    digest = hashlib.sha256(b"emucap-cue-graph-sha256\0")
    files = [("entry.cue", a.cue)] + [
        (m, a.cue.parent / m) for m in a.member if (a.cue.parent / m).exists()
    ]
    for name, p in files:
        label = name.encode()
        digest.update(
            struct.pack("<Q", len(label)) + label + struct.pack("<Q", p.stat().st_size)
        )
        with p.open("rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                digest.update(block)
    return digest.hexdigest()


def probe(a, temp):
    save = temp / "frame.mcs"
    with launch(a, temp / "origin") as (w, host):
        cold = temp / "cold.mcs"
        w.call("save_state", dict(path=str(cold)))
        cold_trace = StateSections(cold.read_bytes())
        assert w.call("status")["frame"] == 0 and cold_trace.history[:8] == b"ECHSTATE"
        w.speed({"mode": "unlimited"})
        assert (
            w.call("step", dict(unit="frames", count=a.warmup))["status"] == "completed"
        )
        before = w.call("get_state")
        w.call("save_state", dict(path=str(save)))
        after = w.call("get_state")
        assert {
            k: v for k, v in before.items() if k != "saved_next_master_dispatch"
        } == after
        raw = save.read_bytes()
        native = StateSections(raw)
        assert native.history[:8] == b"ECHSSFRM"
        assert native.history[72:104].hex() == graph_hash(a)
        tick, source_frame = struct.unpack_from("<QQ", native.history, 104)
        source_fields, original = next_master(w, "saved_next_master_dispatch")
        aligned = original["alignment"]
        assert aligned["save_sha256"] == hashlib.sha256(raw).hexdigest() and aligned[
            "save_bytes"
        ] == len(raw)
        assert (
            aligned["source_frame"] == source_frame
            and aligned["source_clock_tick"] == tick == original["opening_tick"]
        )
        assert (
            aligned["bios_sha256"] == file_digest(a.bios)
            and aligned["disc_game_md5"] == native.history[24:40].hex()
        )
        assert (
            aligned["clock_delta"] == original["clock_tick"] - original["opening_tick"]
        )
        assert aligned["cpu"] == "sh2_master" and len(aligned["r"]) == 16
        pc = aligned["pc"] & 0x1FFFFFFF
        # For the specific prefetches in this fixture, compare with a separate
        # image. A general self-modifying or cached pipeline need not match RAM.
        if pc < a.bios.stat().st_size - 1:
            image = "loaded_bios"
            opcode = int.from_bytes(a.bios.read_bytes()[pc : pc + 2], "big")
        else:
            assert 0x06000000 <= pc < 0x08000000
            offset = pc & 0xFFFFF
            image = "saved_high_work_ram"
            opcode = int.from_bytes(
                native.sections["MAIN"]["WorkRAMH"][offset : offset + 2],
                "big" if native.big_endian else "little",
            )
        assert opcode == aligned["opcode"], (image, hex(pc), hex(opcode), aligned)

        parked = {
            k: native.sections["MAIN"][k].hex()
            for k in ("FrameActive", "DispatchCPU", "SchedulerTime")
            if k in native.sections["MAIN"]
        }
        assert int.from_bytes(native.sections["MAIN"]["FrameActive"], "little") == 0
    cohort = []
    for i in range(2):
        with launch(a, temp / f"restore-{i}") as (w, info):
            assert host["launch_id"] != info["launch_id"]
            if i == 1:
                frame(w)
                # Recompute the wrapper SHA after altering its optical graph.
                forged = temp / "wrong-graph.mcs"
                native_size = len(raw) - len(native.history)
                altered = bytearray(raw)
                altered[native_size + 72] ^= 1
                altered[-32:] = hashlib.sha256(altered[:-32]).digest()
                forged.write_bytes(altered)
                before = w.call("get_state")
                rejection, failed = w.call_result("load_state", dict(path=str(forged)))
                assert failed and "snapshot history" in str(rejection), rejection
                assert before == w.call("get_state")
            w.call("load_state", dict(path=str(save)))
            initial = w.call("get_state")
            assert "restored_first_dispatch" not in initial
            if i == 1:
                # Serializing the reloaded state before resume arms a distinct
                # original-observation callback alongside the restore callback.
                copy = temp / "restored-and-resaved.mcs"
                w.call("save_state", dict(path=str(copy)))
                nested = StateSections(copy.read_bytes())
                assert nested.history[:8] == b"ECHSSFRM", nested.history[:8]
                for key in ("SlaveSH2Pending", "RTC.raw", "RTC.ClockAccum"):
                    assert (
                        nested.sections["SMPC"][key] == native.sections["SMPC"][key]
                    ), key
            fields, restored = next_master(w, "restored_first_dispatch")
            assert fields == source_fields
            assert restored["ordinal"] == 0 and restored["opening_tick"] == 0
            assert restored["clock_tick"] == aligned["clock_delta"]
            assert restored["alignment"] == aligned
            if i == 1:
                same = w.call("get_state")["saved_next_master_dispatch"]
                assert same["clock_tick"] == restored["clock_tick"]
                assert same["alignment"]["save_sha256"] == file_digest(copy)
                for key in (
                    "pc",
                    "opcode",
                    "delay_slot",
                    "r",
                    "sr",
                    "gbr",
                    "vbr",
                    "mach",
                    "macl",
                    "pr",
                ):
                    assert same["alignment"][key] == aligned[key], key
            cohort.append(dict(launch_id=info["launch_id"], observation=restored))
            if i == 1:
                legacy = temp / "native-only.mcs"
                legacy.write_bytes(raw[: len(raw) - len(native.history)])
                w.call("load_state", dict(path=str(legacy)))
                frame(w)
                current = w.call("get_state")
                assert (
                    "restored_first_dispatch" not in current
                    and "saved_next_master_dispatch" not in current
                )
    return dict(
        opcode_image=image,
        slave_enabled=after["slave_sh2_position"]["enabled"],
        smpc={
            k: native.sections["SMPC"][k].hex()
            for k in ("SlaveSH2Pending", "RTC.raw", "RTC.ClockAccum")
        },
        restored_and_resaved=same,
        rejected_rehashed_graph=rejection,
        host=host["host_build"],
        bios_sha256=file_digest(a.bios),
        cue_sha256=file_digest(a.cue),
        members={
            m: file_digest(a.cue.parent / m) if (a.cue.parent / m).is_file() else None
            for m in a.member
        },
        source_launch_id=host["launch_id"],
        parked_scheduler=parked,
        source_fields=source_fields,
        original=original,
        independent_restores=cohort,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", action="store_true")
    parser.add_argument("--archive-frames", type=int, choices=(1, 2), default=2)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--bios", type=Path, required=True)
    parser.add_argument("--cue", type=Path)
    parser.add_argument("--member", action="append", default=[])
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--output", type=Path, required=True)
    a = parser.parse_args()
    for key, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, key, v.resolve())
    with tempfile.TemporaryDirectory(prefix="ss-save-master-") as scratch:
        t = Path(scratch)
        if a.cue is None:
            (t / "fixture.bin").write_bytes(bytes(300 * 2048))
            a.cue = t / "fixture.cue"
            a.cue.write_text(
                'FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
            )
            a.member = ["fixture.bin", "fixture.sbi"]
        report = probe(a, t)
        if a.archive:
            from saturn_save_archive import campaign

            report["archive"] = campaign(
                a, t, t / "frame.mcs", report["original"]["alignment"], launch
            )
    a.output.write_text(json.dumps(report, indent=2) + "\n")
