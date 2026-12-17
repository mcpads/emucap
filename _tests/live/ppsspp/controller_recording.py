"""Qualify archived PSP controller publications and actual HLE copies against a marked guest save."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys

from controller_samples import (
    ROOT,
    MAIN,
    CROSS_LEFT,
    CIRCLE,
    launch,
    stage_declaration,
    state,
    step,
    debug,
    buttons,
    check_copies,
)
from dispatch_recording import OP, FENCE, receipt

CTRL = "psp_controller_event"
CTRL_FENCE = "psp_controller_fence"
KINDS = ("vblank_sample", "timer_sample", "peek", "read", "wake_read")
WORDS = (0x4000, 0x80, 0, 0x2010, 1, 8, 0x100, 0x200, 0x40, 0x8000, 0x20, 0x1000)


def public(cli, *args):
    return json.loads(subprocess.check_output([cli, *map(str, args)]))


def save_fixture(args, folder, mode):
    rom = args.game if mode == "game" else folder / "pad.prx"
    if mode != "game":
        subprocess.run(
            [
                sys.executable,
                ROOT / "_tests/native/psp-dispatch-fixture.py",
                "--source",
                args.source,
                "--output",
                rom,
                "--controller",
                mode,
            ],
            check=True,
        )
    save = folder / "source/entry.ppst"
    with launch(folder / "source", rom, args.bin) as w:
        if mode == "game":
            step(w, args.game_frame)
            # A marked savestate requires a real instruction boundary inside the program.
            for _ in range(64):
                w.call("step", dict(unit="instructions", count=1))
                if MAIN <= state(w)[0]["cpu.pc"] < 0x0A000000:
                    break
            else:
                raise AssertionError("could not park at a retail user dispatch")
        else:
            pc = state(w)[0]["cpu.pc"] + 28
            buttons(w, "a", "left")
            bp = w.call(
                "set_breakpoint",
                dict(
                    kind="exec", memory_type="main", start=pc, end=pc, pause_on_hit=True
                ),
            )
            for _ in range(5):
                step(w, 2)
                regs, h = state(w)
                if regs["cpu.pc"] == pc:
                    if any(e["kind"].endswith("_sample") for e in h["entries"]):
                        break
                    w.call("step", dict(unit="instructions", count=1))
            w.call("clear_breakpoint", dict(id=bp["id"]))
            regs, h = state(w)
            assert regs["cpu.pc"] == pc and h["entries"][-1]["buttons"] == CROSS_LEFT
        before = state(w)
        w.call("save_state", dict(path=str(save)))
        assert state(w) == before
    decl = public(args.bin / "emucap", "inspect-psp-save", save)
    assert decl["sha256"] == hashlib.sha256(save.read_bytes()).hexdigest()
    return rom, decl


def record(
    w,
    folder,
    frames,
    declaration,
    entries=None,
    event_limit=None,
    error=False,
    allow_partial=False,
):
    fence = "psp_allegrex_save_fence" if declaration is not None else FENCE
    limits = {"max_host_ms": 120000}
    if event_limit is not None:
        limits["max_events"] = event_limit
    req = dict(
        origin="external_save_alignment" if declaration else "next_frame_boundary",
        frames=frames,
        require_repeatable=True,
        output_root=str(folder),
        event_classes=[
            "frame_boundary",
            OP,
            fence,
            CTRL,
            CTRL_FENCE,
            "frame_completed",
        ],
        limits=limits,
    )
    if declaration:
        req["save_start"] = declaration
    if entries is not None:
        req["poll_replay"] = {"format": "psp_controller_replay_v1", "entries": entries}
    if allow_partial:
        revision = w.call("status")["capability_revision"]
        result, refused = w.call_result(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=revision,
                arguments=req,
            ),
        )
        if refused:
            assert any(
                tag in json.dumps(result).lower() for tag in ("selector", "replay")
            ), result
            return None
        return result
    return debug(w, "record_window", req, error=error)


def compare_history(h, rows):
    # The diagnostic has an independent 64-event limit. Check every overlapping row by index.
    first = int(h["first_retained"])
    for tick, p in rows:
        if p["sequence"] < first:
            continue
        observed = h["entries"][p["sequence"] - first]
        assert KINDS[p["kind"]] == observed["kind"]
        assert tick == int(observed["service_tick"]) and p["epoch"] == int(h["epoch"])
        for key in (
            "next_cpu_ordinal",
            "sample_sequence",
            "slot",
            "sample_us_low",
            "buttons",
            "analog_le",
            "native_word",
            "guest_address",
        ):
            assert p[key] == int(observed.get(key) or 0), (key, p, observed)
        for key in ("negative", "replayed"):
            assert p[key] == bool(observed.get(key, False))
        syscall = observed.get("syscall") or {}
        assert p["has_syscall"] == bool(syscall)
        for key, field in (
            ("syscall_ordinal", "ordinal"),
            ("syscall_pc", "pc"),
            ("syscall_opcode", "opcode"),
            ("syscall_tick", "dispatch_tick"),
        ):
            assert p[key] == int(syscall.get(field, 0))


def check_window(args, w, ref, planned, fixture):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    path = Path(ref["bundle_path"])
    checked = public(
        args.bin / "emucap",
        "verify-controller-polls",
        path,
        "--manifest-sha256",
        ref["manifest_sha256"],
    )
    cpu = {}
    rows = []
    fences = []
    for member in sorted((path / "events").glob("*.ndjson")):
        with member.open() as stream:
            for line in stream:
                event = json.loads(line)
                p = event["payload"]
                if event["class"] == OP:
                    cpu[p["ordinal"]] = (
                        p["pc"],
                        p["opcode"],
                        event["clock"]["tick"],
                        struct.unpack_from("<II", bytes.fromhex(p["gpr_le"]), 16),
                    )
                if event["class"] in (CTRL, CTRL_FENCE):
                    assert event["clock"]["domain"] == "ppsspp.controller_service"
                    if event["class"] == CTRL:
                        rows.append((event["clock"]["tick"], p))
                    else:
                        fences.append(p)
    opening, closing = fences[0], fences[-1]
    assert not opening["closing"] and closing["closing"]
    assert [p["sequence"] for _, p in rows] == list(
        range(opening["sequence"], closing["sequence"])
    )
    samples = [p for _, p in rows if p["kind"] < 2]
    copies = [p for _, p in rows if p["kind"] >= 2]
    assert [p["sample_sequence"] for p in samples] == list(
        range(opening["samples"] + 1, closing["samples"] + 1)
    )
    interval = checked["psp_controller"]
    assert (interval["first_event"], interval["end_event"], interval["copies"]) == (
        opening["sequence"],
        closing["sequence"],
        len(copies),
    )
    assert checked["polls"] == len(samples)
    assert checked["replayed"] == sum(p["replayed"] for p in samples)
    if planned is not None:
        assert [(p["kind"], p["buttons"]) for p in samples] == [
            (item["selector"], item["controller_word"]) for item in planned
        ]
        assert all(p["replayed"] and p["native_word"] == CIRCLE for p in samples)
    else:
        assert all(
            not p["replayed"] and p["buttons"] == p["native_word"] for p in samples
        )
    for p in copies:
        assert p["has_syscall"] == (p["kind"] in (2, 3)), p
        if p["has_syscall"]:
            pc, op, tick, (dest, count) = cpu[p["syscall_ordinal"]]
            assert (pc, op, tick) == (
                p["syscall_pc"],
                p["syscall_opcode"],
                p["syscall_tick"],
            )
            assert (
                op & 0xFC00003F == 0xC
                and p["syscall_ordinal"] + 1 == p["next_cpu_ordinal"]
            )
            if fixture:
                offset = p["guest_address"] - dest
                assert 0 <= offset < count * 16 and offset % 16 == 0
    h = state(w)[1]
    compare_history(h, rows)
    if fixture:
        check_copies(w, h)
        latest = {p["guest_address"]: p for p in copies}
        for addr, p in latest.items():
            raw = w.call(
                "read_memory", dict(memory_type="main", address=addr - MAIN, length=16)
            )
            assert struct.unpack_from("<III", bytes.fromhex(raw["hex"])) == (
                p["sample_us_low"],
                p["buttons"],
                p["analog_le"],
            )
    return rows


def capture(args, folder, rom, decl, parts, plans, fixture):
    with launch(folder, rom, args.bin) as w:
        decl = stage_declaration(folder, decl)
        buttons(w, "b")
        refs = []
        windows = []
        for i, n in enumerate(parts):
            plan = plans[i] if plans is not None else None
            r = record(w, folder, n, decl if i == 0 else None, plan or None)
            windows.append(check_window(args, w, r, plan, fixture))
            refs.append(r)
        cpu = receipt(args.bin / "emucap", folder, "campaign", refs, False)
        a = decl["alignment"]
        assert cpu["first"] == dict(
            pc=a["pc"],
            opcode=a["opcode"],
            tick=a["tick"],
            ordinal=0,
            frame=a["saved_vblank"],
        )
    return windows, cpu["digest"]


def campaign(args, folder, mode):
    folder.mkdir()
    rom, decl = save_fixture(args, folder, mode)
    split = [2, 2] if mode != "game" else [1, 1]
    baseline, _ = capture(
        args, folder / "baseline", rom, decl, split, None, mode != "game"
    )
    counts = [sum(p["kind"] < 2 for _, p in rows) for rows in baseline]
    assert sum(counts) >= 2
    entries = []
    for rows in baseline:
        for _, p in rows:
            if p["kind"] < 2:
                entries.append(
                    dict(
                        selector=p["kind"],
                        controller_word=WORDS[len(entries) % len(WORDS)],
                    )
                )
    divided = [entries[: counts[0]], entries[counts[0] :]]
    slices, cpu_a = capture(
        args, folder / "split", rom, decl, split, divided, mode != "game"
    )
    whole, cpu_b = capture(
        args, folder / "whole", rom, decl, [sum(split)], [entries], mode != "game"
    )
    assert cpu_a == cpu_b and slices[0] + slices[1] == whole[0]
    kinds = Counter(p["kind"] for _, p in whole[0])
    if mode != "game":
        assert set(kinds) >= {int(mode == "timer"), 2, 3, 4}
        inherited = [
            p for _, p in whole[0] if p["kind"] == 2 and p["sample_sequence"] == 0
        ]
        assert {p["buttons"] for p in inherited} >= {
            CROSS_LEFT,
            CROSS_LEFT ^ 0xFFFFFFFF,
        }
    else:
        assert sum(kinds[k] for k in (2, 3, 4)) > 0
    comparison = public(
        args.bin / "emucap",
        "compare-instruction-campaigns",
        folder / "split/campaign.jsonl",
        folder / "whole/campaign.jsonl",
    )
    with launch(folder / "controls", rom, args.bin) as w:
        decl = stage_declaration(folder / "controls", decl)
        invalid = dict(decl, sha256="0" * 64)
        before = state(w)
        record(w, folder / "controls", 1, invalid, error=True)
        assert state(w) == before
        mismatch = [dict(item) for item in entries]
        mismatch[0]["selector"] = 1 - mismatch[0]["selector"]
        partial = record(
            w, folder / "controls", sum(split), decl, mismatch, allow_partial=True
        )
        if partial is not None:
            assert partial["integrity"] != "complete", partial
            rejected = subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-controller-polls",
                    partial["bundle_path"],
                    "--manifest-sha256",
                    partial["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert rejected.returncode
        assert debug(w, "read_input_polls", {})["replay_remaining"] == 0
        small = record(w, folder / "controls", 2, decl, event_limit=12)
        assert small["integrity"] != "complete", small
        for verifier in ("verify-controller-polls", "verify-instruction-trace"):
            failed = subprocess.run(
                [
                    args.bin / "emucap",
                    verifier,
                    small["bundle_path"],
                    "--manifest-sha256",
                    small["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert failed.returncode, verifier
    return dict(
        samples_per_window=counts,
        kinds=dict(kinds),
        cpu_sha256=cpu_a,
        comparison=comparison,
    )


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    ap.add_argument("--source", type=Path, default=ROOT / "adapters/ppsspp/work/ppsspp")
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--mode", choices=("vblank", "timer"), action="append")
    ap.add_argument("--game", type=Path)
    ap.add_argument("--game-frame", type=int, default=11)
    args = ap.parse_args()
    args.bin, args.source, args.output = (
        args.bin.resolve(),
        args.source.resolve(),
        args.output.resolve(),
    )
    if args.game:
        args.game = args.game.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    modes = (args.mode or ["vblank", "timer"]) + (["game"] if args.game else [])
    for mode in modes:
        result = campaign(args, args.output / mode, mode)
        (args.output / mode / "result.json").write_text(
            json.dumps(result, indent=2) + "\n"
        )
