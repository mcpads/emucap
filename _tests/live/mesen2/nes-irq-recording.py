"""Verify a complete managed RP2A03 service interval and reject rewritten stack/vector evidence."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

fixture = importlib.import_module("nes-irq")
CLASSES = [
    "frame_boundary",
    "nes_rp2a03_irq_block",
    "nes_rp2a03_irq_fence",
    "frame_completed",
]


def corrupt(cli, ref, out, field, phase, offset, expected, block=CLASSES[1]):
    src = Path(ref["bundle_path"])
    dest = out / field / src.name
    shutil.copytree(src, dest)
    manifest = dest / "manifest.json"
    m = json.loads(manifest.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    file = dest / member["path"]
    events = [json.loads(x) for x in file.read_bytes().splitlines()]
    hit = False
    for event in events:
        if event["class"] != block:
            continue
        p = event["payload"]
        data = bytearray.fromhex(p["data"])
        for i in range(0, len(data), 51 if block == "nes_dmc_irq_block" else 46):
            if data[i + 38] == phase:
                if field == "bad-initial-source":
                    # Replace the opening low->high assertion with an end-cycle
                    # sample which still sees low. The following CPU row sees
                    # high with no intervening source change.
                    assert i == 0 and data[i + 45] == 0
                    data[i + 38] = data[i + 39] = data[i + 42] = 0
                else:
                    data[i + offset] ^= 1
                p["data"] = data.hex()
                hit = True
                break
        if hit:
            break
    assert hit, phase
    raw = b"".join(
        json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
    )
    file.write_bytes(raw)
    member["sha256"] = hashlib.sha256(raw).hexdigest()
    member["bytes"] = m["counters"]["bytes"] = len(raw)
    raw = json.dumps(m, separators=(",", ":")).encode()
    manifest.write_bytes(raw)
    v = subprocess.run(
        [
            cli,
            "verify-nes-irq",
            dest,
            "--manifest-sha256",
            hashlib.sha256(raw).hexdigest(),
        ],
        capture_output=True,
        text=True,
    )
    assert v.returncode and expected in v.stderr, v.stderr


def run(a):
    out = a.output.resolve()
    out.mkdir(parents=True)
    rom = a.rom.resolve() if a.rom else out / "test.nes"
    prefix = (
        "nes_dmc_irq" if a.dmc else "nes_apu_frame_irq" if a.apu else "nes_rp2a03_irq"
    )
    classes = [c.replace("nes_rp2a03_irq", prefix) for c in CLASSES]
    if not a.rom:
        if a.dmc or a.apu:
            importlib.import_module(
                "nes-dmc-irq" if a.dmc else "nes-apu-irq"
            ).cartridge(rom)
        else:
            fixture.cartridge(rom, a.both)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if a.binary:
        env["MESEN_BIN"] = str(a.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    bins = a.bin.resolve()
    w = Witness(out, env, bins / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("nes", rom)
        status = w.call("status")
        assert set(classes) <= {
            e["id"] for e in status["recording_capability"]["event_classes"]
        }

        def capture(origin, frames, **opt):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=frames,
                        event_classes=classes,
                        output_root=str(out),
                        **opt
                    ),
                ),
            )

        def report(ref, good=True):
            x = subprocess.run(
                [
                    bins / "emucap",
                    "verify-nes-irq",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ],
                capture_output=True,
                text=True,
            )
            assert (x.returncode == 0) == good, (ref, x.stderr)
            return json.loads(x.stdout) if good else x.stderr

        initial = report(capture("launch_first_instruction", 1))
        # A public frame step does not promise the native recording halt. Retain
        # a bounded lead-in receipt so the next window starts at its exact fence.
        lead_in = (
            report(capture("next_frame_boundary", a.skip_frames))
            if a.skip_frames
            else None
        )
        firstref = capture("next_frame_boundary", 8)
        first = report(firstref)
        second = report(capture("next_frame_boundary", 8))
        assert first["frames"][-1]["closing"] == second["frames"][0]["opening"]
        if a.dmc and not a.rom:
            stats = first["observations"]["dmc"]
            assert all(
                stats[k] > 0
                for k in (
                    "dma_gets",
                    "delivered_bytes",
                    "address_wraps",
                    "loop_restarts",
                    "terminal_irq_assertions",
                    "high_control_clears",
                    "high_enable_clears",
                    "sole_dmc_irq_admissions",
                )
            )
            assert stats["terminal_to_sole_admission_cpu_ticks"]["min"] > 0
            for field, phase, offset, reason in [
                ("bad-dma-return", 16, 39, "NES DMC delivered byte differs"),
                ("bad-increment", 16, 48, "invalid NES DMC post-consume"),
                ("bad-terminal", 17, 50, "invalid NES DMC terminal IRQ"),
                ("bad-loop", 21, 48, "invalid NES DMC loop reload"),
                ("bad-loop-irq-enable", 21, 50, "invalid NES DMC loop reload"),
                ("bad-terminal-master", 17, 16, "unpaired NES DMC terminal transition"),
                ("bad-enable", 19, 36, "invalid NES DMC enable clear"),
            ]:
                corrupt(
                    bins / "emucap",
                    firstref,
                    out,
                    field,
                    phase,
                    offset,
                    reason,
                    classes[1],
                )
        elif a.apu and not a.rom:
            stats = first["observations"]["apu"]
            assert all(
                stats[k] > 0
                for k in (
                    "assertions",
                    "repeated_assertions",
                    "status_reads",
                    "high_status_clears",
                    "inhibit_writes",
                    "high_inhibit_clears",
                    "sole_frame_irq_admissions",
                )
            )
            assert stats["assertion_to_sole_admission_cpu_ticks"]["min"] > 0
            for field, phase, offset, reason in [
                (
                    "bad-initial-source",
                    15,
                    None,
                    "NES CPU disagrees with APU frame IRQ source",
                ),
                ("bad-assert", 15, 42, "invalid NES APU four-step IRQ assertion"),
                ("bad-status", 16, 36, "invalid NES APU status read"),
                ("bad-inhibit", 17, 36, "invalid NES APU inhibit write"),
                (
                    "bad-source-byte",
                    0,
                    45,
                    "NES CPU disagrees with APU frame IRQ source",
                ),
            ]:
                corrupt(
                    bins / "emucap",
                    firstref,
                    out,
                    field,
                    phase,
                    offset,
                    reason,
                    classes[1],
                )
        elif not a.rom:
            stats = first["observations"]
            assert all(
                stats[k] > 0
                for k in [
                    "masked_irq_samples",
                    "hardware_entries",
                    "brk_entries",
                    "irq_vectors",
                    "nmi_vectors",
                ]
            ), stats
            assert (
                stats[
                    (
                        "simultaneous_irq_nmi_admission"
                        if a.both
                        else "irq_admissions_selecting_nmi"
                    )
                ]
                > 0
            )
            assert (
                stats["hardware_accept_to_pc_cpu_ticks"]["min"]
                == stats["hardware_accept_to_pc_cpu_ticks"]["max"]
                == 7
            )
            assert (
                stats["brk_execution_to_pc_cpu_ticks"]["min"]
                == stats["brk_execution_to_pc_cpu_ticks"]["max"]
                == 5
            )
            for field, phase, offset, reason in [
                ("bad-stack", 3, 39, "invalid NES IRQ phase"),
                ("bad-vector", 5, 36, "invalid NES IRQ phase"),
                ("bad-return", 14, 32, "invalid NES IRQ phase"),
                ("bad-ordinal", 0, 0, "row ordinal or clock"),
            ]:
                corrupt(bins / "emucap", firstref, out, field, phase, offset, reason)
        failed = capture("next_frame_boundary", 2, limits=dict(max_events=4))
        assert failed["integrity"] == "lossy"
        report(failed, False)
        result = dict(
            initial=initial, first=first, second=second, loss=failed["integrity"]
        )
        if lead_in is not None:
            assert lead_in["frames"][-1]["closing"] == first["frames"][0]["opening"]
            result["lead_in"] = lead_in
        return result
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("output", "bin"):
        p.add_argument("--" + k, type=Path, required=True)
    groups = p.add_mutually_exclusive_group()
    groups.add_argument("--dmc", action="store_true")
    groups.add_argument("--apu", action="store_true")
    p.add_argument("--both", action="store_true")
    p.add_argument("--binary", type=Path)
    p.add_argument("--rom", type=Path)
    p.add_argument(
        "--skip-frames",
        type=int,
        default=0,
        help="advance this many guest frames after the initial capture",
    )
    a = p.parse_args()
    if a.skip_frames < 0 or a.skip_frames and not a.rom:
        p.error("--skip-frames requires an explicit --rom and a nonnegative count")
    res = run(a)
    (a.output / "results.json").write_text(json.dumps(res, indent=2))
