"""Verify native HuC6280 data-read ownership and actual direct two-button pad responses."""

import argparse
import hashlib
import shutil
import json
from pathlib import Path
import subprocess
import sys

from pce_launch import launch_args
from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

PAD = ["pce_pad_read", "pce_pad_read_fence"]
CPU = ["pce_cpu_instruction", "pce_instruction_fence"]


def cartridge(path):
    image = bytearray(32768)
    # Page 0 = I/O, page 1 = WRAM; read 4 different aliases and keep the bytes in WRAM.
    code = bytearray.fromhex("a9ff 5301 a9f8 5302")
    for lines in range(4):
        code.extend((0xA9, lines, 0x8D, 0, 0x10, 0xAD, lines, 0x10, 0x8D, lines, 0x20))
    code.extend(bytes.fromhex("4c08e0"))
    image[: len(code)] = code
    image[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(image)


def session(args, rom, folder, direct, classes, frames):
    folder.mkdir()
    bundles = folder / "bundles"
    bundles.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCE_DIRECT_PAD="1" if direct else "0",
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        arguments = launch_args(w, folder, rom)
        launch = w.call(
            "launch", dict(arguments, start_frozen=True, sound=False, display=False)
        )
        verify_launch(launch, args.binary)
        if args.system_card:
            staged = Path(launch["emucap_home"]) / "firmware/syscard3.pce"
            assert staged.read_bytes() == args.system_card.read_bytes()
        status = w.call("status")
        cap = status["recording_capability"]
        assert ("pce_pad_read" in {c["id"] for c in cap["event_classes"]}) == direct
        if args.system_card:
            assert "pce_hucard_instruction" not in {
                c["id"] for c in cap["event_classes"]
            }
        assert not cap.get("repeatability")
        if not direct:
            return []
        if args.content and args.start_frame:
            w.call("step", dict(unit="frames", count=args.start_frame))
        rows, receipts = [], []
        for i, length in enumerate(frames):
            origin = (
                "reset_release"
                if i == 0 and not args.content
                else "next_frame_boundary"
            )
            params = dict(
                output_root=str(bundles),
                origin=origin,
                frames=length,
                event_classes=["frame_boundary", *classes, "frame_completed"],
            )
            if not args.content:
                movie = folder / f"input-{i}.movie"
                movie.write_text("".join(f"{j}:i,right\n" for j in range(length)))
                params["input_path"] = str(movie)
            rec = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=params,
                ),
            )
            assert rec["integrity"] == "complete", rec
            bundle = Path(rec["bundle_path"])
            verify_bundle_host(bundle, launch)
            method = (
                "verify-controller-polls"
                if classes == PAD
                else "verify-instruction-trace"
            )
            receipt = json.loads(
                subprocess.check_output(
                    [
                        args.bin / "emucap",
                        method,
                        bundle,
                        "--manifest-sha256",
                        rec["manifest_sha256"],
                    ]
                )
            )
            if classes == PAD and receipts:
                assert (
                    receipts[-1]["closing_native_count"]
                    == receipt["opening_native_count"]
                )
                assert receipts[-1]["closing_tick"] == receipt["opening_tick"]
            receipts.append(receipt)
            for member in sorted((bundle / "events").glob("*.ndjson")):
                for line in member.open():
                    event = json.loads(line)
                    if event["class"] == classes[0]:
                        rows.append(
                            dict(tick=event["clock"]["tick"], **event["payload"])
                        )
        (folder / "receipts.json").write_text(json.dumps(receipts, indent=2))
        return rows
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def reject_mutations(folder, args):
    source = next((folder / "split/bundles").glob("capture-*/manifest.json")).parent
    for field, target, issue in (
        ("nibble", PAD[0], "returned nibble"),
        ("physical", PAD[0], "coordinate"),
        ("ordinal", PAD[1], "closing counter"),
    ):
        bundle = folder / ("wrong-" + field) / source.name
        shutil.copytree(source, bundle)
        manifest = json.loads((bundle / "manifest.json").read_bytes())
        member = next(m for m in manifest["members"] if m["role"] == "events")
        path = bundle / member["path"]
        rows = [json.loads(line) for line in path.read_bytes().splitlines()]
        row = next(
            r
            for r in rows
            if r["class"] == target and (target == PAD[0] or r["payload"]["closing"])
        )
        row["payload"][field] ^= 1
        data = b"".join(
            json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
        )
        path.write_bytes(data)
        member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
        encoded = json.dumps(manifest, separators=(",", ":")).encode()
        (bundle / "manifest.json").write_bytes(encoded)
        result = subprocess.run(
            [
                args.bin / "emucap",
                "verify-controller-polls",
                bundle,
                "--manifest-sha256",
                hashlib.sha256(encoded).hexdigest(),
            ],
            capture_output=True,
            text=True,
        )
        assert result.returncode and issue in result.stderr, (field, result.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument(
        "--system-card",
        type=Path,
        help="Require pad owner opcode bytes to match this staged CD BIOS",
    )
    parser.add_argument("--content", type=Path)
    parser.add_argument("--start-frame", type=int, default=0)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    cart = args.content.resolve() if args.content else out / "input.pce"
    if not args.content:
        cartridge(cart)
    session(args, cart, out / "multitap", False, PAD, [])
    split = session(args, cart, out / "split", True, PAD, [1, 1])
    if args.content:
        assert split, "no guest controller read in selected interval"
    else:
        joined = session(args, cart, out / "joined", True, PAD, [2])
        cpu = session(args, cart, out / "cpu", True, CPU, [2])
        reject_mutations(out, args)
        assert split == joined and len(split) > 4
        for n, row in enumerate(split):
            b = n % 4
            assert (row["ordinal"], row["sel"], row["clr"]) == (
                n,
                bool(b & 1),
                bool(b & 2),
            )
            assert (row["logical"], row["physical"]) == (0x1000 + b, 0x1FF000 + b)
            assert row["nibble"] == (13 if b & 1 else 14), row
            assert row["value"] == 0xB0 | row["nibble"]
            i = row["owner_ordinal"]
            assert (cpu[i]["pc"], cpu[i]["opcode"], cpu[i]["tick"]) == (
                row["pc"],
                0xAD,
                row["owner_tick"],
            )
            assert row["owner_tick"] <= row["tick"]
            if i + 1 < len(cpu):
                assert cpu[i + 1]["opcode"] == 0x8D and cpu[i + 1]["a"] == row["value"]
    system_card = None
    if args.system_card:
        assert args.content and cart.suffix.lower() == ".cue"
        bios = args.system_card.read_bytes()
        cpu = session(args, cart, out / "cpu-system-card", True, CPU, [1, 1])
        owners = {r["ordinal"]: r for r in cpu}
        sites = set()
        for read in split:
            op = owners[read["owner_ordinal"]]
            assert (op["pc"], op["opcode"], op["tick"]) == (
                read["pc"],
                read["opcode"],
                read["owner_tick"],
            )
            offset = op["physical"]
            # Direct absolute LDA operand and physical MPR mapping are witnessed on this System Card.
            assert op["opcode"] == 0xAD and bios[offset : offset + 3] == bytes(
                [0xAD]
            ) + read["logical"].to_bytes(2, "little")
            bank = op[f"mpr{op['pc'] >> 13}"]
            assert (bank << 13) | (op["pc"] & 0x1FFF) == offset < len(bios)
            sites.add((op["pc"], bank, offset))
        system_card = dict(
            sha256=hashlib.sha256(bios).hexdigest(),
            opcode_sites=sorted(sites),
            dispatches=len(cpu),
        )
    summary = dict(
        reads=len(split),
        system_card=system_card,
        first=split[:4],
        last=split[-1],
        counts_by_value={
            v: sum(r["value"] == v for r in split)
            for v in sorted({r["value"] for r in split})
        },
    )
    (out / "result.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
