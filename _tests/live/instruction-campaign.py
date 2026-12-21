#!/usr/bin/env python3
"""Record adjoining frame windows in a managed launch and verify the combined native interval."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

from observation_speed import ROOT, Witness, free_port
from support import campaign_member_path


def run(args):
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    bundles = out / "bundles"
    bundles.mkdir()
    witness = Witness(out, dict(os.environ, EMUCAP_EMU_HOME=str(out / "home"),
                                 EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port())))
    mesen = args.system in ("snes", "nes", "gb", "gbc", "gba", "gamegear")
    msx = args.system in ("msx", "msx1", "msx2", "msx2p")
    neogeo = args.system in ("neogeo_mvs", "neogeo_aes", "neogeo_cd")
    if args.cpu == "spc700":
        opcode, fence = "snes_spc_dispatch", "snes_spc_instruction_counter_fence"
    elif neogeo:
        opcode, fence = "neogeo_m68k_instruction", "neogeo_m68k_instruction_fence"
    elif args.system == "xbox":
        opcode, fence = "xbox_x86_instruction_block", "xbox_x86_instruction_fence"
    elif msx:
        opcode, fence = "msx_z80_instruction", "msx_z80_instruction_fence"
    elif args.system == "saturn":
        opcode, fence = "saturn_master_instruction", "saturn_master_instruction_fence"
    elif mesen:
        prefix = "snes" if args.system == "snes" else "mesen"
        opcode = prefix + "_cpu_dispatch"
        fence = prefix + "_instruction_counter_fence"
    else:
        opcode = args.system + "_cpu_instruction"
        fence = args.system + "_instruction_fence"
    origin = "launch_first_instruction" if mesen and args.system != "snes" else "reset_release"
    if msx or neogeo or args.system in ("saturn", "xbox"):
        origin = "next_frame_boundary"
    classes = ["frame_boundary", opcode, fence, "frame_completed"]
    index = out / "index.jsonl"
    manifest_chain = bytes(32)
    launch = None
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.launch_frozen(args.system, args.content, media_members=args.media_member,
                                       freeze_after_attach=msx or neogeo,
                                       execution_profile="instruction_recording" if args.system == "xbox" else None)
        if args.system == "xbox":
            witness.speed({"mode": "unlimited"})
            witness.call("step", {"unit": "frames", "count": 1})
        for number in range(args.windows):
            status = witness.call("status")
            result = witness.call("debug", dict(operation="record_window",
                known_capability_revision=status["capability_revision"], arguments=dict(
                    origin=origin if number == 0 else "next_frame_boundary", frames=args.frames,
                    event_classes=classes, output_root=str(bundles))))
            assert result["integrity"] == "complete" and result["frames"] == args.frames, result
            path = Path(result["bundle_path"])
            with index.open("a") as stream:
                if number == 0:
                    scope = json.loads((path / "manifest.json").read_bytes())["scope"]
                    stream.write(json.dumps(dict(origin=origin, f_start=scope["f_start"],
                                f_end=scope["f_start"] + args.windows * args.frames)) + "\n")
                stream.write(json.dumps(dict(bundle_path=campaign_member_path(path, out),
                            manifest_sha256=result["manifest_sha256"])) + "\n")
            manifest_chain = hashlib.sha256(b"emucap-instruction-campaign-v1\0" + manifest_chain
                                            + bytes.fromhex(result["manifest_sha256"])).digest()
    finally:
        try:
            if launch:
                witness.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            witness.process.close()
    cli = ROOT / "target/release/emucap"
    command = [cli, "verify-instruction-campaign", index]
    receipt = json.loads(subprocess.check_output(command))
    assert receipt["runtime"]["launch_id"] == launch["launch_id"]
    if args.cpu:
        assert receipt["cpu"] == args.cpu
    assert receipt["f_end"] - receipt["f_start"] == args.windows * args.frames
    assert receipt["windows"] == args.windows and receipt["chain_sha256"] == manifest_chain.hex()
    path = out / "receipt.json"
    path.write_text(json.dumps(receipt, indent=2) + "\n")
    subprocess.run(command + ["--compare-receipt", path], check=True, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", required=True, choices=("snes", "nes", "gb", "gbc", "gba",
                        "gamegear", "md", "psx", "pce", "wswan", "ngp", "pcfx", "saturn", "msx", "msx1", "msx2", "msx2p",
                        "neogeo_mvs", "neogeo_aes", "neogeo_cd", "xbox"))
    parser.add_argument("--content", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--windows", type=int, default=3)
    parser.add_argument("--frames", type=int, default=1, help="frames per window")
    parser.add_argument("--cpu", choices=("spc700",), help="record the selected auxiliary CPU")
    parser.add_argument("--media-member", action="append", default=[], help="expected indirect media member")
    args = parser.parse_args()
    if args.cpu == "spc700" and args.system != "snes":
        parser.error("spc700 requires --system snes")
    if args.windows < 1 or args.frames < 1:
        parser.error("the witness needs at least one positive-length window")
    run(args)
