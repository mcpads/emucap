"""Exercise TLCS shared RAM handoff, chip reset, asynchronous NMI and sound execution."""

import argparse
import json
from host_identity import host_environment, verify_launch, verify_bundle_host
import subprocess
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from dispatch_window import dispatch_window

OP = "ngp_z80_instruction"
FENCE = OP + "_fence"
PROGRAM = bytes.fromhex(
    "31 f0 0f 01 34 12 3e 09 08 dd 21 78 56 3e 5a 32 00 80 fb 00 76 18 fd"
)


def cartridge(path, mode):
    rom = bytearray(65536)
    rom[0x1C:0x20] = (0x200100).to_bytes(4, "little")
    rom[0x23] = 0x10
    rom[0x24:0x30] = b"EMUCAP SOUND"
    # TLCS BC = length, XDE = destination, XHL = source, LDIR.
    main = bytearray.fromhex("31 70 00 42 00 70 00 00 43 00 06 20 00 83 11")
    if mode == "nmi-disabled":
        main.extend(bytes.fromhex("08 ba 01"))
    elif mode != "disabled":
        main.extend(bytes.fromhex("08 b9 55"))
        if mode == "irq":
            main.extend(bytes.fromhex("08 27 20 08 28 04 08 20 08"))
        if mode == "handoff":
            main.extend(bytes(240))
            main.extend(bytes.fromhex("08 ba 01"))
            main.extend(bytes(240))
            # Copy the Z80's comm-latch response into observable TLCS work RAM.
            main.extend(bytes.fromhex("31 01 00 42 00 42 00 00 43 bc 00 00 00 83 11"))
            main.extend(bytes.fromhex("08 b9 aa 08 b9 55"))
    main.extend(bytes.fromhex("68 fe"))
    rom[0x100 : 0x100 + len(main)] = main
    program = bytes.fromhex("3c 18 fd") if mode == "restore" else PROGRAM
    rom[0x600 : 0x600 + len(program)] = program
    rom[0x638:0x63D] = bytes.fromhex("d3 00 fb ed 4d")
    rom[0x666:0x669] = bytes.fromhex("3c ed 45")
    path.write_bytes(rom)


def run(args, mode, rom, folder):
    folder.mkdir()
    bundles = folder / "bundles"
    bundles.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    records = []
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="ngp",
                content_path=str(rom),
                display=False,
                sound=False,
                start_frozen=True,
            ),
        )
        status = w.call("status")
        verify_launch(launch, args.binary)
        assert {OP, FENCE, "ngp_cpu_instruction", "ngp_instruction_fence"} <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }

        def capture(cold, frames=1):
            report, fences, digest, events = dispatch_window(
                w.call,
                args.bin / "emucap",
                bundles,
                status,
                "reset_release" if cold else "next_frame_boundary",
                "ngp",
                40,
                relative_to_start=True,
                opcode=OP,
                fence=FENCE,
                frames=frames,
            )
            verify_bundle_host(bundles / report["capture_id"], launch)
            opening, closing = [e["payload"] for e in fences]
            state = w.call("get_state")
            parked = state["sound_z80_position"]
            assert parked == w.call("get_state")["sound_z80_position"]
            assert parked["domain"] == "ngp.z80_tstates" and parked["valid"]
            assert (
                state["processor_observation"]["clock"]["domain"]
                == "ngp.scheduler_tick"
            )
            assert parked["tick"] == fences[-1]["clock"]["tick"]
            assert parked["next_ordinal"] == closing["ordinal"]
            assert all(
                parked[k] == closing[k]
                for k in (
                    "epoch",
                    "enabled",
                    "halted",
                    "irq_entries",
                    "nmi_entries",
                    "chip_resets",
                    "halt_refreshes",
                )
            )
            assert (
                closing["ordinal"] - opening["ordinal"] == report["instruction_records"]
            )
            records.append(
                dict(report=report, fences=fences, relative_digest=digest, first=events)
            )
            return events, fences

        events, fences = capture(True)
        open_f, close = (f["payload"] for f in fences)
        assert (
            open_f["ordinal"],
            open_f["chip_resets"],
            open_f["nmi_entries"],
            fences[0]["clock"]["tick"],
        ) == (0, 1, 1, 17)
        if mode in ("disabled", "nmi-disabled"):
            assert not events and not close["enabled"]
            assert close["nmi_entries"] == 1 + (mode == "nmi-disabled")
            assert fences[-1]["clock"]["tick"] == (34 if mode == "nmi-disabled" else 17)
        elif mode == "handoff":
            assert (
                w.call("read_memory", dict(memory_type="ram", address=0x200, length=1))[
                    "hex"
                ].lower()
                == "5a"
            )
            rows = [e["payload"] for e in events]
            assert [(r["pc"], r["opcode"]) for r in rows[:2]] == [
                (0x66, 0x3C),
                (0x67, 0xED),
            ]
            events, rows = events[2:], rows[2:]
            expected = [
                (0, 0x31),
                (3, 1),
                (6, 0x3E),
                (8, 8),
                (9, 0xDD),
                (13, 0x3E),
                (15, 0x32),
                (18, 0xFB),
                (19, 0),
                (20, 0x76),
            ]
            assert [(r["pc"], r["opcode"]) for r in rows[:10]] == expected, rows
            assert [
                e["clock"]["tick"] - events[0]["clock"]["tick"] for e in events[:10]
            ] == [0, 10, 20, 27, 31, 45, 52, 65, 69, 73]
            assert (
                rows[2]["sp"],
                rows[2]["bc"],
                rows[4]["af2"] >> 8,
                rows[5]["ix"],
            ) == (0xFF0, 0x1234, 9, 0x5678)
            assert any(r["pc"] == 0x66 and r["opcode"] == 0x3C for r in rows)
            assert sum(r["pc"] == 0 for r in rows) == 2
            assert close["nmi_entries"] == close["chip_resets"] == 2
            assert (
                close["enabled"] and close["halted"] and close["halt_refreshes"] > 100
            )
            partial = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin="reset_release",
                        frames=1,
                        event_classes=["frame_boundary", OP, FENCE],
                        limits=dict(max_events=4),
                        output_root=str(bundles),
                    ),
                ),
            )
            assert partial["dropped"] > 0
            rejected = subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    partial["bundle_path"],
                    "--manifest-sha256",
                    partial["manifest_sha256"],
                ],
                capture_output=True,
            )
            assert rejected.returncode != 0
        elif mode == "irq":
            assert close["irq_entries"] > 0 and close["halt_refreshes"] > 0
            assert any(
                e["payload"]["pc"] == 0x38 and e["payload"]["opcode"] == 0xD3
                for e in events
            )
        elif mode == "restore":
            save = folder / "active.state"
            w.call("save_state", dict(path=str(save)))
            _, before = capture(False)
            index = folder / "campaign.jsonl"
            entries = [dict(origin="reset_release", f_start=0, f_end=2)]
            for item in records:
                proof = item["report"]
                entries.append(
                    dict(
                        bundle_path=str(Path("bundles") / proof["capture_id"]),
                        manifest_sha256=proof["manifest_sha256"],
                    )
                )
            index.write_text("".join(json.dumps(item) + "\n" for item in entries))
            campaign = json.loads(
                subprocess.check_output(
                    [args.bin / "emucap", "verify-instruction-campaign", index]
                )
            )
            assert campaign["cpu"] == "z80" and campaign["windows"] == 2
            (folder / "campaign.json").write_text(json.dumps(campaign, indent=2) + "\n")
            w.call("load_state", dict(path=str(save)))
            status = w.call("status")
            _, after = capture(False)
            assert before[0]["payload"]["epoch"] < after[0]["payload"]["epoch"]
            assert records[-1]["relative_digest"] == records[-2]["relative_digest"]
        elif mode == "commercial":
            for frames in (60, 120, 300, 600):
                if events:
                    break
                w.call("step", dict(unit="frames", count=frames))
                events, _ = capture(False)
                if events:
                    break
            assert events, "no active commercial sound program in sampled windows"
            _, following = capture(False)
            assert (
                following[0]["payload"]["ordinal"]
                == records[-2]["fences"][-1]["payload"]["ordinal"]
            )
            assert following[0]["clock"] == records[-2]["fences"][-1]["clock"]
        (folder / "result.json").write_text(json.dumps(records, indent=2) + "\n")
        return [(r["relative_digest"], r["fences"]) for r in records]
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, help="Pin a native binary (default: use managed discovery)")
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--commercial", type=Path)
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    for mode in ("handoff", "disabled", "nmi-disabled", "irq", "restore"):
        rom = args.output / (mode + ".ngc")
        cartridge(rom, mode)
        digest = run(args, mode, rom, args.output / mode)
        if mode == "handoff":
            assert run(args, mode, rom, args.output / "handoff-second") == digest
    if args.commercial:
        rom = args.commercial.resolve(strict=True)
        real = run(args, "commercial", rom, args.output / "commercial")
        assert run(args, "commercial", rom, args.output / "commercial-second") == real
