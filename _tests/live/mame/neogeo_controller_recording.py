#!/usr/bin/env python3
"""Verify Neo Geo guest controller reads on a single marked state and two independent restores."""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from neogeo_saved_dispatch import (
    BIOS,
    FENCE,
    OP,
    ROOT,
    SAVE_FENCE,
    advance,
    cli,
    index,
    launch,
)

READ = "neogeo_controller_read"
READ_FENCE = "neogeo_controller_read_fence"
FORMAT = "neogeo_controller_poll_replay_v1"
BASE = 0x100800
DEST = 0x102000
# PC offset -> true operand address, read size, selector
OPERANDS = {
    6: (0x300000, 2, 0),
    12: (0x340000, 2, 1),
    18: (0x380000, 2, 2),
    24: (0x300002, 1, 0),
    30: (0x340002, 1, 1),
}


def prepare_guest(args, work, script="neogeo_controller_guest.lua", save_frame=None):
    path = work / "guest.sta"
    debugger = work / "go.cmd"
    debugger.write_text("go\n")
    binary = (
        args.binary or ROOT / "adapters/mame-neogeo/work/mame"
    ).parent / "mame.raw"
    if args.system == "neogeo_mvs":
        machine = [args.content.stem]
    elif args.system == "neogeo_aes":
        machine = ["aes", "-cart", args.content.stem, "-bios", "japan"]
    else:
        machine = ["neocdz", "-cdrom", str(args.content), "-bios", "official"]
    opts = ["-rompath", f"{args.bios.parent};{args.content.parent}"]
    if args.hash_dir:
        opts += ["-hashpath", str(args.hash_dir)]
    elif args.system == "neogeo_aes":
        opts += ["-hashpath", str(ROOT / "adapters/mame-neogeo/work/mame-src/hash")]
    command = [
        binary,
        *machine,
        *opts,
        "-debug",
        "-debugger",
        "none",
        "-debugscript",
        debugger,
        "-autoboot_delay",
        "0",
        "-autoboot_script",
        Path(__file__).with_name(script).resolve(),
        "-videodriver",
        "dummy",
        "-video",
        "none",
        "-sound",
        "none",
        "-skip_gameinfo",
        "-noreadconfig",
        "-nothrottle",
        "-seconds_to_run",
        str(3 + (save_frame or 0) // 50),
    ]
    with (work / "fixture.log").open("w") as log:
        subprocess.run(
            command,
            check=True,
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=90,
            cwd=work,
            env=dict(
                os.environ,
                EMUCAP_NEO_CONTROLLER_STATE=str(path),
                EMUCAP_NEO_STOCK_FRAME=str(save_frame) if save_frame is not None else "",
                EMUCAP_NEO_CONTROLLER_OVERFLOW="1" if args.mode == "overflow" else "0",
            ),
        )
    assert path.exists(), (work / "fixture.log").read_text()
    assert path.read_bytes()[:8] == b"MAMESAVE"
    return path


def capture(w, work, frames, declaration, plan=None, limit=None):
    opts = dict(
        frames=frames,
        origin="next_frame_boundary",
        output_root=str(work),
        event_classes=[
            "frame_boundary",
            OP,
            FENCE,
            READ,
            READ_FENCE,
            "frame_completed",
        ],
        limits={"max_host_ms": 30000},
    )
    if declaration is not None:
        opts.update(save_start=declaration, origin="external_save_alignment")
        opts["event_classes"][2] = SAVE_FENCE
    if plan is not None:
        opts["poll_replay"] = {"format": FORMAT, "entries": plan}
    if limit is not None:
        opts["limits"]["max_events"] = limit
    return w.call_result(
        "debug",
        dict(
            operation="record_window",
            arguments=opts,
            known_capability_revision=w.call("status")["capability_revision"],
        ),
    )


def inspect(args, w, ref, fixture, plan):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    bundle = Path(ref["bundle_path"])
    proof = cli(
        args,
        "verify-controller-polls",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    )
    owners, reads, fences = {}, [], []
    for part in sorted((bundle / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                event = json.loads(line)
                tag, p = event["class"], event["payload"]
                if tag == OP:
                    owners[p["ordinal"]] = (
                        p["pc"],
                        p["opcode"],
                        p["a0"],
                        event["clock"]["tick"],
                    )
                elif tag == READ:
                    assert event["clock"]["domain"] == "mame.device_execute"
                    reads.append((p, event["clock"]["tick"]))
                elif tag == READ_FENCE:
                    fences.append(p)
    opening, closing = fences[0], fences[-1]
    assert not opening["closing"] and closing["closing"]
    assert [p["index"] for p, _ in reads] == list(
        range(opening["ordinal"], closing["ordinal"])
    )
    assert proof["polls"] == len(reads) and proof["replayed"] == (
        len(reads) if plan is not None else 0
    )
    if plan is not None:
        assert len(plan) == len(reads)
    expected_ram = {}
    changed_ram = {}
    for i, (p, tick) in enumerate(reads):
        mask = (
            (0x0500 if args.system == "neogeo_mvs" else 0x0F00)
            if p["selector"] == 2
            else 0xFF00
        )
        assert p["replay_mask"] == mask
        assert p["replayed"] == (plan is not None)
        if plan is None:
            assert p["native_word"] == p["applied_word"]
        else:
            entry = plan[i]
            assert (entry["selector"], entry["controller_word"]) == (
                p["selector"],
                p["supplied_word"],
            )
            assert p["applied_word"] == (p["native_word"] & ~mask | p["supplied_word"])
        if fixture:
            pc, opcode, dest, cpu_tick = owners[p["next_cpu_ordinal"] - 1]
            address, width, select = OPERANDS[pc - BASE]
            assert opcode == (0x30F9 if width == 2 else 0x10F9)
            assert cpu_tick <= tick and (address, select) == (
                p["address"],
                p["selector"],
            )
            assert p["mem_mask"] == (0xFFFF if width == 2 else 0xFF00)
            result = p["applied_word"].to_bytes(2, "big")[:width]
            assert DEST <= dest < DEST + 4096
            for offset, value in enumerate(result):
                assert dest + offset not in expected_ram
                expected_ram[dest + offset] = value
                if p["native_word"].to_bytes(2, "big")[offset] != value:
                    changed_ram[dest + offset] = [
                        p["native_word"].to_bytes(2, "big")[offset],
                        value,
                    ]
    if fixture:
        assert set(OPERANDS.values()) == {
            (p["address"], 2 if p["mem_mask"] == 0xFFFF else 1, p["selector"])
            for p, _ in reads
        }
        lo, hi = min(expected_ram), max(expected_ram) + 1
        ram_base = 0 if args.system == "neogeo_cd" else 0x100000
        guest_bytes = bytes.fromhex(
            w.call(
                "read_memory",
                dict(memory_type="ram", address=lo - ram_base, length=hi - lo),
            )["hex"]
        )
        assert all(
            guest_bytes[addr - lo] == value for addr, value in expected_ram.items()
        )
        assert all(p["address"] != 0x300001 for p, _ in reads)
        assert any(pc == BASE + 36 for pc, _, _, _ in owners.values()), (
            "low-byte control did not execute"
        )
        if args.system == "neogeo_mvs":
            assert any(
                pc == BASE + 42 and op == 0x3239 for pc, op, _, _ in owners.values()
            )
            assert all(p["address"] != 0x300080 for p, _ in reads)
    return reads, dict(
        count=len(reads),
        cpu=len(owners),
        ram_bytes_checked=len(expected_ram),
        ram_bytes_changed_by_replay=len(changed_ram),
        changed_ram_examples=list(changed_ram.items())[:4],
        distinct_applied_words=len({p["applied_word"] for p, _ in reads}),
        selectors=dict(Counter(p["selector"] for p, _ in reads)),
        first=opening,
        last=closing,
        manifest_sha256=ref["manifest_sha256"],
    )


def incomplete(ref, failed):
    if failed:
        return {"admission_error": ref}
    manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())
    terminal = manifest["terminal"]
    return {
        **{
            k: terminal[k]
            for k in (
                "reason",
                "integrity",
                "operation_outcome",
                "execution_outcome",
                "final_execution_state",
                "final_frame",
            )
        },
        **manifest["loss"],
        "cleanup": manifest["cleanup"],
        "manifest_sha256": ref["manifest_sha256"],
    }


def build_identity(runtime):
    return {
        key: runtime[key]
        for key in (
            "system",
            "server_build",
            "adapter_build",
            "emulator_build",
            "emulator_patchset_sha256",
            "loaded_rom_regions_sha256",
            "firmware_manifest_sha256",
        )
    }


def run(args, folder, rom):
    folder.mkdir()
    decl_path = folder / "mark.sta"
    with launch(args, folder / "source") as (w, _):
        if rom is not None:
            w.call("load_state", dict(path=str(rom)))
            frame = w.call("status")["frame"] + 1
        else:
            frame = args.start_frame
        advance(w, frame)
        w.call("save_state", dict(path=str(decl_path), mark_external_origin=True))
    decl = cli(args, "inspect-neogeo-save", decl_path)
    if args.mode == "overflow":
        out = folder / "loss"
        with launch(args, out) as (w, _):
            from neogeo_saved_dispatch import record

            cpu_only = record(w, out, 1, decl)
            proof = cli(
                args,
                "verify-instruction-trace",
                cpu_only["bundle_path"],
                "--manifest-sha256",
                cpu_only["manifest_sha256"],
            )
            observed = 0
            for part in sorted(
                (Path(cpu_only["bundle_path"]) / "events").glob("*.ndjson")
            ):
                with part.open() as stream:
                    for line in stream:
                        event = json.loads(line)
                        if (
                            event["class"] == OP
                            and event["payload"]["opcode"] == 0x3011
                        ):
                            assert event["payload"]["a1"] == 0x300000
                            observed += 1
            assert observed > 8192, observed
            ref, failed = capture(w, out, 1, decl)
            if failed:
                assert any(
                    tag in json.dumps(ref).lower()
                    for tag in ("loss", "lost", "capacity", "overflow")
                ), ref
            else:
                assert ref["integrity"] != "complete", ref
                check = subprocess.run(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ],
                    capture_output=True,
                )
                assert check.returncode
            assert w.call("status")["state"] == "frozen"
            return dict(
                runtime=build_identity(
                    json.loads(
                        (Path(cpu_only["bundle_path"]) / "manifest.json").read_text()
                    )["runtime"]
                ),
                guest_loads=observed,
                cpu=proof["instruction_records"],
                qualification=incomplete(ref, failed),
            )
    result, patterns, comparisons = {}, [], []
    for label, parts in (("baseline", (1, 1)), ("split", (1, 1)), ("whole", (2,))):
        out = folder / label
        with launch(args, out) as (w, _):
            cap = w.call("status")["recording_capability"]
            assert cap["poll_replay"] == FORMAT and {READ, READ_FENCE} <= {
                c["id"] for c in cap["event_classes"]
            }
            refs, windows, normalized = [], [], []
            for i, n in enumerate(parts):
                plan = (
                    None
                    if label == "baseline"
                    else patterns[i]
                    if label == "split"
                    else sum(patterns, [])
                )
                ref, failed = capture(w, out, n, decl if i == 0 else None, plan)
                assert not failed, ref
                reads, window = inspect(args, w, ref, rom is not None, plan)
                windows.append(window)
                normalized.extend(
                    [
                        [tick, {k: v for k, v in p.items() if k != "epoch"}]
                        for p, tick in reads
                    ]
                )
                refs.append(ref)
                if label == "baseline":
                    entries = []
                    for p, _ in reads:
                        # For stock games use the same guest-visible bits so the replay can
                        # retain the observed control flow. The RAM fixture checks changed bits.
                        word = p["native_word"] & p["replay_mask"]
                        if rom is not None:
                            word = ((p["index"] * 73 + 19) << 8) & p["replay_mask"]
                        entries.append(
                            dict(selector=p["selector"], controller_word=word)
                        )
                    patterns.append(entries)
            assert any(window["count"] for window in windows), windows
            if label != "baseline" and rom is not None:
                assert (
                    sum(window["ram_bytes_changed_by_replay"] for window in windows) > 3
                )
            loc, campaign = index(args, out, refs)
            if label != "baseline":
                comparisons.append(loc)
            result[label] = dict(
                windows=windows,
                total=campaign["instruction_records"],
                stream_sha256=hashlib.sha256(
                    json.dumps(
                        normalized, sort_keys=True, separators=(",", ":")
                    ).encode()
                ).hexdigest(),
            )
    assert result["split"]["stream_sha256"] == result["whole"]["stream_sha256"]
    comparison = cli(args, "compare-instruction-campaigns", *comparisons)
    result["independent_guest_sha256"] = comparison["dispatch_sha256"]
    result["runtime"] = build_identity(comparison["first"]["runtime"])
    result["save_sha256"] = decl["sha256"]
    if rom is not None:
        work = folder / "limits"
        with launch(args, work) as (w, _):
            wrong = [dict(e) for e in patterns[0]]
            wrong[0]["selector"] = 1 if wrong[0]["selector"] != 1 else 0
            for tag, plan, limit in (
                ("wrong_selector", wrong, None),
                ("short_plan", patterns[0][:-1], None),
                ("long_plan", patterns[0] + [patterns[0][-1]], None),
                ("low_budget", None, 6),
            ):
                ref, failed = capture(w, work, 1, decl, plan, limit)
                if failed:
                    assert any(
                        s in json.dumps(ref).lower()
                        for s in ("replay", "input", "loss", "budget", "trace")
                    ), ref
                else:
                    assert ref["integrity"] != "complete", ref
                    verify = subprocess.run(
                        [
                            args.bin / "emucap",
                            "verify-controller-polls",
                            ref["bundle_path"],
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ],
                        capture_output=True,
                    )
                    assert verify.returncode
                assert w.call("status")["state"] == "frozen"
                result[tag] = incomplete(ref, failed)
            # Both input replay failures and the event-budget cutoff must relinquish input and CPU hooks.
            good, failed = capture(w, work, 1, decl, patterns[0])
            assert not failed, good
            _, recovery = inspect(args, w, good, True, patterns[0])
            first = result["split"]["windows"][0]
            for key in (
                "count",
                "cpu",
                "ram_bytes_changed_by_replay",
                "changed_ram_examples",
            ):
                assert recovery[key] == first[key]
            result["same_host_recovery"] = recovery
    return result


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--system", required=True, choices=BIOS)
    for key in ("content", "bios", "output"):
        ap.add_argument("--" + key, required=True, type=Path)
    for key in ("binary", "hash-dir", "scratch"):
        ap.add_argument("--" + key, type=Path)
    ap.add_argument("--bin", type=Path, default=ROOT / "target/release")
    ap.add_argument("--start-frame", type=int, required=True)
    ap.add_argument("--mode", choices=["fixture", "stock", "overflow"], required=True)
    args = ap.parse_args()
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="neo-controller-", dir=args.scratch) as tmp:
        folder = Path(tmp)
        state = prepare_guest(args, folder) if args.mode != "stock" else None
        result = run(args, folder / "capture", state)
        (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
