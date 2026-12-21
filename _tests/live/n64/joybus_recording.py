#!/usr/bin/env python3
"""Verify rendered-frame R4300 and Joybus records against a generated SI DMA guest."""

import argparse
import gzip
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import struct
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from input_poll_replay import imm, address, bytes_for

MOVIE = [0x817F3280, 0xA6250840, 0x7F800105, 0x58D62621, 0xCD910648]
from dispatch_recording import campaign, CLASSES as CPU

POLL, FENCE = "n64_joybus_response", "n64_joybus_fence"
CLASSES = CPU + [POLL, FENCE]
RAM = 0x003F2000


def crc(data, seed=0xF8CA4DDC):
    mask = 0xFFFFFFFF
    t1 = t2 = t3 = t4 = t5 = t6 = seed
    for (d,) in struct.iter_unpack(
        ">I", data[0x1000:0x101000].ljust(0x100000, b"\x00")
    ):
        t4 = (t4 + (t6 + d > mask)) & mask
        t6 = (t6 + d) & mask
        t3 ^= d
        r = ((d << (d & 31)) | (d >> (32 - (d & 31)))) & mask
        t5 = (t5 + r) & mask
        t2 ^= r if t2 > d else t6 ^ d
        t1 = (t1 + (t5 ^ d)) & mask
    return struct.pack(">II", t6 ^ t4 ^ t3, t5 ^ t2 ^ t1)


def rom(template, out):
    data = bytearray(template.read_bytes())
    assert data[:4] == bytes.fromhex("37804012")
    data[::2], data[1::2] = data[1::2], data[::2]
    base = int.from_bytes(data[8:12], "big")
    pc = 0x800FB45C
    hole = 0x91000
    routine = 0xB0000000 + hole
    pos = 0x1000 + pc - base
    original = bytes.fromhex("8fbf001427bd001803e0000800000000")
    assert data[pos : pos + 16] == original and not any(data[hole : hole + 2048])
    assert crc(data) == data[16:24]
    data[pos : pos + 16] = bytes_for(address(31, routine) + [0x03E00008, 0])
    regs = [8, 9, 10, 11, 12, 13, 14, 15]
    code = [imm(9, 29, 29, -64)] + [imm(63, r, 29, 8 * i) for i, r in enumerate(regs)]
    for r, v in [
        (8, 0xA4800000),
        (9, 0xA0000000 | RAM),
        (10, RAM),
        (11, 0x1FC007C0),
        (12, 0x01040100),
        (13, 0xFE),
    ]:
        code += address(r, v)
    code += [imm(43, 12, 9, 0), imm(43, 13, 9, 4), imm(9, 12, 0, 1), imm(40, 12, 9, 63)]

    def wait():
        code.extend(
            [
                imm(35, 12, 8, 24),
                imm(12, 12, 12, 1),
                imm(5, 12, 0, -3),
                0,
                imm(43, 0, 8, 24),
            ]
        )

    code.extend([imm(43, 10, 8, 0), imm(43, 11, 8, 16)])
    wait()
    code.extend([imm(43, 10, 8, 0), imm(43, 11, 8, 4)])
    wait()
    # Copy the actual four returned PIF bytes into a guest-owned 256-word history.
    code += [
        imm(35, 14, 9, 64),
        imm(12, 15, 14, 255),
        (15 << 16) | (15 << 11) | (2 << 6),
        (15 << 21) | (9 << 16) | (15 << 11) | 0x21,
    ]
    for i in range(4):
        code.extend([imm(36, 12, 9, 3 + i), imm(40, 12, 15, 128 + i)])
    code.extend([imm(9, 14, 14, 1), imm(43, 14, 9, 64)])
    code.extend(imm(55, r, 29, i * 8) for i, r in enumerate(regs))
    code.extend([imm(9, 29, 29, 64), 0x8FBF0014, 0x03E00008, 0x27BD0018])
    stub = bytes_for(code)
    data[hole : hole + len(stub)] = stub
    data[16:24] = crc(data)
    out.write_bytes(data)


def run(args, path, parts):
    path.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(path / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_M64P_ROOT=str(args.native),
        EMUCAP_M64P_BIN=str(args.bin / "emucap-mupen64plus"),
    )
    if args.default_repo:
        env["EMUCAP_REPO_ROOT"] = str(args.default_repo.resolve())
        env.pop("EMUCAP_M64P_ROOT", None)
        env.pop("EMUCAP_M64P_BIN", None)
    w = Witness(path, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="n64",
                content_path=str(args.out / "joybus.z64"),
                display=False,
                sound=False,
            ),
        )
        if w.call("status")["state"] != "frozen":
            w.call("pause")
        status = w.call("status")
        revision = status["capability_revision"]

        def debug(op, params, error=False):
            return w.call(
                "debug",
                dict(
                    operation=op, arguments=params, known_capability_revision=revision
                ),
                error=error,
            )

        def mem(off, n):
            return bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="rdram", address=RAM + off, length=n),
                )["hex"]
            )

        at = w.call("step", dict(unit="frames", count=1))["frame"]
        assert at <= 90, at
        while at < 90:
            at = w.call("step", dict(unit="frames", count=min(30, 90 - at)))["frame"]
        common = args.out / "base.state"
        state = w.call(
            "save_state",
            {"path": str(common if len(parts) > 1 else path / "discarded-start.state")},
        )
        if args.verified_restore:
            assert status["verified_state_load"]["argument"] == "expected_sha256"
            assert (
                "load_state" in status["methods"]
                and "load_state_verified" not in status["methods"]
            )
            image = common.read_bytes()
            expected = hashlib.sha256(image).hexdigest()
            if len(parts) > 1:
                assert (state["bytes"], state["sha256"]) == (len(image), expected)
            marker_offset = 0x800
            marker = mem(marker_offset, 4)
            w.call(
                "write_memory",
                dict(
                    memory_type="rdram",
                    address=RAM + marker_offset,
                    hex=bytes(v ^ 255 for v in marker).hex(),
                ),
            )

            def frozen_position():
                page = debug("read_input_polls", {})
                return dict(
                    frame=w.call("status")["frame"],
                    cpu=w.call("get_state", {"groups": ["cpu"]})["state"],
                    samples=page["last_sequence"],
                    epoch=page["clock_epoch"],
                    guest=mem(marker_offset, 4).hex(),
                )

            unchanged = frozen_position()
            assert unchanged["guest"] != marker.hex()
            mismatch = w.call(
                "load_state",
                dict(path=str(common), expected_sha256="0" * 64),
                error=True,
            )
            assert (
                "SHA-256 mismatch" in str(mismatch) and frozen_position() == unchanged
            )
            wrong_game = bytearray(gzip.decompress(image))
            assert wrong_game[:8] == b"M64+SAVE"
            wrong_game[12:44] = b"0" * 32
            for name, invalid in [
                ("truncated", image[:32]),
                (
                    "different-cartridge",
                    gzip.compress(wrong_game, compresslevel=1, mtime=0),
                ),
            ]:
                malformed = path / (name + ".state")
                malformed.write_bytes(invalid)
                w.call(
                    "load_state",
                    dict(
                        path=str(malformed),
                        expected_sha256=hashlib.sha256(invalid).hexdigest(),
                    ),
                    error=True,
                )
                assert frozen_position() == unchanged, name
            loaded = w.call(
                "load_state", dict(path=str(common), expected_sha256=expected.upper())
            )
            assert (
                loaded["sha256"],
                loaded["bytes"],
                loaded["state"],
                loaded["path"],
            ) == (expected, len(image), "frozen", str(common))
            assert mem(marker_offset, 4) == marker
            (path / "restore.json").write_text(
                json.dumps(
                    dict(
                        unchanged=unchanged,
                        restored_marker=marker.hex(),
                        mismatched_hash_rejected=True,
                        invalid_native_state_rejected=True,
                        different_cartridge_rejected=True,
                        receipt=loaded,
                    ),
                    indent=2,
                )
            )
        else:
            loaded = w.call("load_state", {"path": str(common)})
        at = w.call("step", dict(unit="frames", count=1))["frame"]
        before = debug("read_input_polls", {})
        assert before["entries"] and all(
            e["next_dispatch_ordinal"] is None for e in before["entries"]
        )
        q = dict(
            generation=launch["launch_id"],
            clock_epoch=before["clock_epoch"],
            after_sequence=before["last_sequence"],
            entries=[dict(selector=1, controller_word=v) for v in MOVIE],
        )
        debug(
            "queue_input_poll_replay",
            dict(q, after_sequence=q["after_sequence"] + 1),
            error=True,
        )
        debug(
            "queue_input_poll_replay",
            dict(q, entries=[dict(selector=1, controller_word=0xC000)]),
            error=True,
        )
        debug("queue_input_poll_replay", q)
        debug("queue_input_poll_replay", q, error=True)
        debug("set_input", dict(buttons=["a"]), error=True)
        debug(
            "record_window",
            dict(
                event_classes=CPU + [POLL],
                origin="next_frame_boundary",
                frames=1,
                output_root=str(path),
            ),
            error=True,
        )
        initial = int.from_bytes(mem(64, 4), "big")
        runs = []
        for frames in parts:
            ref = debug(
                "record_window",
                dict(
                    event_classes=CLASSES,
                    origin="next_frame_boundary",
                    frames=frames,
                    output_root=str(path),
                ),
            )
            assert ref["integrity"] == "complete", ref
            runs.append(ref)
        proof = campaign(args.bin / "emucap", path, runs)
        last = int.from_bytes(mem(64, 4), "big")
        words = [
            int.from_bytes(mem(128 + 4 * (i % 256), 4), "little")
            for i in range(initial, last)
        ]
        entries = debug("read_input_polls", dict(after_sequence=q["after_sequence"]))[
            "entries"
        ]
        observed = []
        custom = []
        expected_dir = path / "expected"
        expected_dir.mkdir()
        for i, ref in enumerate(runs):
            latest = None
            window = []
            for f in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
                for line in f.open():
                    e = json.loads(line)
                    if e["class"] == CPU[1]:
                        latest = e["payload"]
                    if e["class"] == POLL:
                        v = e["payload"]
                        assert latest["ordinal"] + 1 == v["next_dispatch_ordinal"]
                        observed.append(dict(v, committed_tick=e["clock"]["tick"]))
                        window.append(v)
                        if 0xB0091000 <= latest["pc"] < 0xB0091800:
                            custom.append(v["controller_word"])
            plan = expected_dir / f"{i}.json"
            plan.write_text(
                json.dumps(
                    [
                        {"selector": 1, "controller_word": MOVIE[e["replay_index"]]}
                        for e in window
                        if e["replayed"]
                    ]
                )
            )
            subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-controller-polls",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                    "--expected-replay",
                    plan,
                ],
                check=True,
                stdout=subprocess.DEVNULL,
            )
        assert len(observed) == len(entries)
        for archive, sample in zip(observed, entries, strict=True):
            assert (
                archive["sequence"],
                archive["epoch"],
                archive["committed_tick"],
                archive["next_dispatch_ordinal"],
            ) == (
                sample["sequence"],
                sample["clock_epoch"],
                sample["clock"]["value"],
                sample["next_dispatch_ordinal"],
            )
            assert (
                sample["clock"]["domain"] == "mupen64plus.committed_count"
                and sample["clock"]["valid"]
            )
            assert tuple(sample["bytes"]) == tuple(
                archive["controller_word"].to_bytes(4, "little")
            )
            assert (
                sample["replayed"] == archive["replayed"]
                and (sample["replay_id"] or 0) == archive["replay_id"]
                and (sample["replay_index"] or 0) == archive["replay_index"]
            )
        w.call("step", dict(unit="frames", count=1))
        outside = debug(
            "read_input_polls", dict(after_sequence=entries[-1]["sequence"])
        )["entries"]
        assert outside and all(e["next_dispatch_ordinal"] is None for e in outside)
        actual = [e["controller_word"] for e in observed]
        assert actual == [e["controller_word"] for e in entries] == MOVIE + [0], actual
        assert words == custom == MOVIE[::2], (initial, last, words, custom)
        assert proof["controller_polls"]["polls"] == len(actual) and proof[
            "controller_polls"
        ]["replayed"] == len(MOVIE)
        if len(parts) > 1:
            sys.path.insert(0, str(ROOT / "_tests/live/mesen2"))
            forge = importlib.import_module("snes-poll-recording").change_poll_counter
            for field in ("next_dispatch_ordinal", "sequence", "epoch", "replay_index"):
                ref = forge(path, runs[0], field, (POLL,))
                failed = subprocess.run(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ],
                    capture_output=True,
                )
                assert failed.returncode and b"Joybus" in failed.stderr, failed.stderr
            plan = expected_dir / "wrong.json"
            plan.write_text(json.dumps([{"selector": 1, "controller_word": 0}]))
            failed = subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-controller-polls",
                    runs[0]["bundle_path"],
                    "--manifest-sha256",
                    runs[0]["manifest_sha256"],
                    "--expected-replay",
                    plan,
                ],
                capture_output=True,
            )
            assert (
                failed.returncode and b"expected Joybus replay differs" in failed.stderr
            ), failed.stderr

        (path / "result.json").write_text(
            json.dumps(
                dict(
                    words=words,
                    checked_response_coordinates=observed,
                    initial=initial,
                    end=last,
                    save=state,
                    load=loaded,
                    proof=proof,
                ),
                indent=2,
            )
            + "\n"
        )
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for f in ["native", "bin", "out"]:
        p.add_argument("--" + f, type=Path, required=True)
    p.add_argument(
        "--default-repo",
        type=Path,
        help="Use this checkout for normal native runtime discovery without host/adapter overrides",
    )
    p.add_argument(
        "--verified-restore",
        action="store_true",
        help="require exact save bytes and check frozen refusal before replay",
    )
    args = p.parse_args()
    args.out.mkdir(parents=True)
    rom(args.native / "m64p_test_rom.v64", args.out / "joybus.z64")
    run(args, args.out / "split", [1, 1, 1])
    run(args, args.out / "whole", [3])
    subprocess.run(
        [
            args.bin / "emucap",
            "compare-instruction-campaigns",
            args.out / "split/campaign.jsonl",
            args.out / "whole/campaign.jsonl",
        ],
        check=True,
    )
