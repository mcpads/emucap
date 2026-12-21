#!/usr/bin/env python3
"""Exercise native master SH-2 wait, standby, and exception dispatch using synthetic pipelines."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from state_sections import StateSections

OPCODE = "saturn_master_instruction"
FENCE = "saturn_master_instruction_fence"


def pipeline(checkpoint, destination, decoded, opcode, standby):
    state = StateSections(checkpoint.read_bytes())
    cpu = state.sections["SH2-M"]
    order = "big" if state.big_endian else "little"
    for field, value in (("Pipe_ID", decoded << 24 | opcode), ("EPending", 0),
                         ("SBYCR", 0x80 if standby else 0), ("Standby", 0)):
        cpu[field] = value.to_bytes(len(cpu[field]), order)
    cpu["CtrlRegs"] = (0xf0).to_bytes(4, order) + cpu["CtrlRegs"][4:]  # Mask IRQs.
    state.sections["EMUCAP-MSH2"]["sleep_phase"] = b"\x00"
    destination.write_bytes(state.encode())
    return int.from_bytes(cpu["PC_ID"], order)


def run(binary, bios, out, mcp):
    out.mkdir(parents=True, exist_ok=False)
    bundles = out / "bundles"
    bundles.mkdir()
    cue = out / "fixture.cue"
    with (out / "fixture.bin").open("wb") as stream:
        stream.truncate(300 * 2048)
    cue.write_text('FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n')
    env = dict(os.environ, EMUCAP_MEDNAFEN_FIRMWARE=str(bios.parent),
               EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT))
    if binary:
        env["MEDNAFEN_BIN"] = str(binary)
    else:
        env.pop("MEDNAFEN_BIN", None)
        name = "mednafen.exe" if os.name == "nt" else "mednafen"
        binary = ROOT / "adapters" / "mednafen" / "work" / "mednafen" / "src" / name
    witness = Witness(out, env, mcp)

    def record(require_valid=True):
        result, failed = witness.call_result("debug", dict(operation="record_window",
            known_capability_revision=witness.call("status")["capability_revision"], arguments=dict(
                frames=1, origin="next_frame_boundary", event_classes=["frame_boundary", OPCODE, FENCE, "frame_completed"],
                output_root=str(bundles), limits={"max_host_ms": 30000})))
        if not require_valid:
            assert failed and result["error"]["code"] == "recording_failed", result
            assert "no verifiable frame origin" in result["error"]["message"], result
            return dict(rejected=True, reason=result["error"]["message"])
        assert not failed, result
        bundle = Path(result["bundle_path"])
        count, first, fences = 0, None, []
        with (bundle / "events/segment-000.ndjson").open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] == FENCE:
                    fences.append(event)
                elif event["class"] == OPCODE:
                    if first is None:
                        first = event["payload"]
                    assert event["payload"]["ordinal"] == fences[0]["payload"]["ordinal"] + count
                    count += 1
        assert [f["payload"]["closing"] for f in fences] == [False, True]
        assert fences[1]["payload"]["ordinal"] - fences[0]["payload"]["ordinal"] == count
        assert fences[1]["clock"]["tick"] > fences[0]["clock"]["tick"]
        return dict(count=count, first=first, fences=fences, manifest_sha256=result["manifest_sha256"])

    reports = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "bios_sha256": hashlib.sha256(bios.read_bytes()).hexdigest()}
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.launch_frozen("saturn", cue, media_members=["fixture.bin", "fixture.sbi"])
        try:
            assert launch["host_build"]["binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()
            witness.call("step", {"unit": "frames", "count": 1})
            checkpoint = out / "frame.mcs"
            witness.call("save_state", {"path": str(checkpoint)})
            for name, decoded, opcode in (("sleep", 0x78, 0x001b), ("standby", 0x78, 0x001b),
                                          ("illegal", 0x00, 0xffff), ("slot_illegal", 0x80, 0xffff)):
                fixture = out / (name + ".mcs")
                pc = pipeline(checkpoint, fixture, decoded, opcode, name == "standby")
                witness.call("load_state", {"path": str(fixture)})
                report = reports[name] = record()
                assert report["first"]["pc"] == pc and report["first"]["opcode"] == opcode, report
                assert report["first"]["delay_slot"] == (name == "slot_illegal")
                if name in ("sleep", "standby"):
                    assert report["count"] == 1, report
                    waiting = out / (name + "-waiting.mcs")
                    witness.call("save_state", {"path": str(waiting)})
                    report["following"] = record()
                    witness.call("load_state", {"path": str(waiting)})
                    report["restored"] = record()
                    assert report["following"]["count"] == report["restored"]["count"] == 0
            # Both pseudo-handlers re-decode the retained low halfword when the
            # pending IRQ is masked or the DMA burst has already ended.
            for name, decoded in (("spurious_irq", 0xff), ("ended_dma_burst", 0xfe)):
                fixture = out / (name + ".mcs")
                pc = pipeline(checkpoint, fixture, decoded, 0x001b, False)
                witness.call("load_state", {"path": str(fixture)})
                report = reports[name] = record()
                assert report["count"] == 1 and report["first"]["pc"] == pc
                assert report["first"]["opcode"] == 0x001b and not report["first"]["delay_slot"]
            legacy = StateSections(checkpoint.read_bytes())
            del legacy.sections["EMUCAP-MSH2"]
            order = "big" if legacy.big_endian else "little"
            for field in ("PC_IF", "PC_ID"):
                legacy.sections["SH2-M"][field] = (0xdeadbeef).to_bytes(4, order)
            legacy_path = out / "legacy-stale-pc.mcs"
            legacy_path.write_bytes(legacy.encode())
            witness.call("load_state", {"path": str(legacy_path)})
            reports["legacy"] = record(require_valid=False)
            witness.call("step", {"unit": "frames", "count": 1})
            recovered = record()
            assert recovered["count"] > 0 and recovered["first"]["pc"] != 0xdeadbeef
            reports["legacy"]["after_pipeline_refill"] = recovered
        finally:
            witness.call("stop", {"launch_id": launch["launch_id"]})
    finally:
        witness.process.close()
    (out / "result.json").write_text(json.dumps(reports, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="default: installed Mednafen from launch.sh")
    parser.add_argument("--bios", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--mcp", type=Path)
    args = parser.parse_args()
    run(args.binary.resolve(strict=True) if args.binary else None, args.bios.resolve(strict=True), args.output.resolve(), args.mcp)
