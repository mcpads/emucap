#!/usr/bin/env python3
"""Qualify the pc9801rs MAME producer on a generated dual-floppy or a local raw HDI."""

import argparse
import errno
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
from collections import Counter

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from neogeo_recording import Witness, campaign, free_port

OP = "pc98_mame_i386sx_instruction"
FENCE = OP + "_fence"
CLASSES = ["frame_boundary", OP, FENCE, "frame_completed"]
# 16-bit real-mode loop with distinctive 32-bit register value and REP MOVSB.
BOOT = bytes.fromhex(
    "eb009090fafc0e1f0e0766b87856341266b9436587a9be0000bf0006b90700f3a4660534120000ebe1"
)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def generated(out):
    disk = bytearray(1261568)
    disk[: len(BOOT)] = BOOT
    disk[510:512] = disk[1022:1024] = b"\x55\xaa"
    primary = out / "guest.hdm"
    primary.write_bytes(disk)
    secondary = out / "second.d88"
    image = bytearray(0x2B0)
    image[0x1B] = 0x20
    for cylinder in range(77):
        for head in range(2):
            track = cylinder * 2 + head
            struct.pack_into("<I", image, 0x20 + 4 * track, len(image))
            for sector in range(1, 9):
                header = bytearray(16)
                struct.pack_into("<BBBBH", header, 0, cylinder, head, sector, 3, 8)
                struct.pack_into("<H", header, 14, 1024)
                image.extend(header)
                image.extend(bytes(1024))
    struct.pack_into("<I", image, 0x1C, len(image))
    secondary.write_bytes(image)
    return primary, secondary


def verify(cli, entry, generated, images):
    path = Path(entry["bundle_path"])
    manifest = json.loads((path / "manifest.json").read_text())
    proof = json.loads(
        subprocess.check_output(
            [
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                entry["manifest_sha256"],
            ]
        )
    )
    assert proof["producer_coverage"]["status"] == "native_ordinals"
    assert (
        manifest["terminal"]["integrity"] == "complete"
        and manifest["cleanup"]["hooks"] == "released"
    )
    stats = Counter()
    modes = Counter()
    examples = []
    matches = []
    seen = set()
    next_pc = None
    span = b""

    for member in sorted((path / "events").glob("*.ndjson")):
        with member.open() as stream:
            for line in stream:
                e = json.loads(line)
                if e["class"] != OP:
                    continue
                p = e["payload"]
                stats["dispatches"] += 1
                assert (
                    e["clock"]["domain"] == "mame.device_execute"
                    and p["rep_resume"] == 0
                )
                data = bytes.fromhex(p["instruction_bytes"])
                mask = p["fetched_mask"]
                assert (
                    p["byte_count"] == len(data) and mask & 1 and mask >> len(data) == 0
                )
                assert all(mask >> i & 1 or b == 0 for i, b in enumerate(data))
                modes[(p["default_operand_width"], p["operand_width"])] += 1
                assert 0 <= p["outcome"] <= 2
                if images and len(matches) < 5 and len(seen) < 2000:
                    if p["pc"] != next_pc or mask != (1 << len(data)) - 1:
                        span = b""
                    if mask == (1 << len(data)) - 1:
                        span = (span + data)[-32:]
                        next_pc = p["pc"] + len(data)
                        if len(span) == 32 and span not in seen:
                            seen.add(span)
                            for drive, image in images.items():
                                offset = image.find(span)
                                if offset >= 0:
                                    matches.append(
                                        dict(
                                            device=drive,
                                            offset=offset,
                                            linear_pc=next_pc - 32,
                                            byte_count=32,
                                            sha256=hashlib.sha256(span).hexdigest(),
                                        )
                                    )
                                    break
                if p["rep_prefix"]:
                    stats["rep"] += 1
                    stats["iterations"] += p["rep_iterations"]
                if data == b"\x66\xb8\x78\x56\x34\x12":
                    stats["synthetic_opcode"] += 1
                if (
                    len(examples) < 5
                    and p["outcome"] == 0
                    and mask == (1 << len(data)) - 1
                ):
                    examples.append([p["pc"], data.hex()])
    assert stats["dispatches"] > 0, stats
    if generated:
        assert stats["synthetic_opcode"] > 0 and stats["iterations"] > 0, stats
    return dict(
        stats=dict(stats),
        modes={str(k): v for k, v in modes.items()},
        samples=examples,
        matching_disk_spans=matches,
        scope=manifest["scope"],
    )


def run(args, d, primary, second, frames):
    d.mkdir()
    output = d / "bundles"
    output.mkdir()
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(d / "home"),
        EMUCAP_PORT=str(free_port()),
        MAME_ROMPATH=args.rompath,
    )
    if args.binary:
        env["MAME_BIN"] = str(args.binary)
    if args.bridge:
        env["EMUCAP_PC98_BRIDGE_BIN"] = str(args.bridge)
    w = Witness(d, env, args.bin / "emucap-mcp")
    session = None
    before = {str(p): sha(p) for p in [primary, second] if p}
    images = {"primary": primary.read_bytes()} if args.expect_disk_code else {}
    if args.expect_disk_code and second:
        images["secondary"] = second.read_bytes()
    try:
        w.process.initialize()
        launch = dict(
            system="pc98",
            pc98_backend="mame",
            content_path=str(primary),
            display=False,
            sound=False,
        )
        if second:
            launch["content_path2"] = str(second)
        session = w.call("launch", launch)
        status = w.call("status")
        assert status["contracts"]["state"] == "validated", status["contracts"]
        assert set(CLASSES) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }
        if status["state"] != "frozen":
            w.call("pause")
        status = w.call("status")

        def debug(method, params, error=False):
            return w.call(
                "debug",
                dict(
                    operation=method,
                    arguments=params,
                    known_capability_revision=status["capability_revision"],
                ),
                error=error,
            )

        def record(n, error=False, **kw):
            return debug(
                "record_window",
                dict(
                    frames=n,
                    origin="next_frame_boundary",
                    event_classes=CLASSES,
                    output_root=str(output),
                    **kw,
                ),
                error,
            )

        mounted = {
            d["device"]: Path(d["path"])
            for d in status["mounted_media"]
            if d["mounted"]
        }
        assert len(mounted) == len(before) and all(
            str(p) not in before for p in mounted.values()
        ), mounted
        info = w.call("get_rom_info")
        table = info["loaded_rom_regions"]
        assert (
            info["loaded_rom_regions_sha256"]
            == hashlib.sha256(
                json.dumps(
                    table, sort_keys=True, separators=(",", ":"), ensure_ascii=False
                ).encode()
            ).hexdigest()
        )
        current = status["frame"]
        if current >= args.start_frame:
            raise RuntimeError(("initial frame after requested origin", current))
        w.call("step", dict(unit="frames", count=args.start_frame - current))
        entries = []
        windows = []
        for n in frames:
            ref = record(n)
            entries.append(ref)
            windows.append(verify(args.bin / "emucap", ref, not args.content, images))
        if args.expect_disk_code:
            assert any(w["matching_disk_spans"] for w in windows), windows
        proof = campaign(args.bin / "emucap", d, "campaign", entries)
        host = status["emulator_identity"]["host_build"]
        for field in (
            "firmware_manifest_sha256",
            "runtime_components_sha256",
            "loaded_rom_regions_sha256",
        ):
            assert proof["runtime"][field] == host[field]
        assert proof["runtime"]["content"]["sha256"] == before[str(primary)]
        for drive in host["runtime_components"]["media"]:
            assert drive["sha256"] in before.values()
        loss = None
        media_check = None
        if len(frames) > 1:
            partial = record(1, limits={"max_events": 4})
            m = json.loads((Path(partial["bundle_path"]) / "manifest.json").read_text())
            assert (
                m["terminal"]["integrity"] == "unverifiable"
                and m["loss"]["truncated"]
                and m["loss"]["dropped"] > 0
                and m["cleanup"]["hooks"] == "released"
            )
            assert subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    partial["bundle_path"],
                    "--manifest-sha256",
                    partial["manifest_sha256"],
                ],
                capture_output=True,
            ).returncode
            loss = m["loss"]
            if second:
                target = mounted["flop2"]
                assert not target.samefile(second) and sha(target) == before[str(second)]
                original = target.read_bytes()
                altered = bytes([original[100] ^ 1])
                try:
                    writable = target.open("r+b")
                except PermissionError as error:
                    # Windows MAME can hold the staged disk without FILE_SHARE_WRITE.
                    if os.name != "nt" or error.errno != errno.EACCES or getattr(error, "winerror", None) not in (None, 32):
                        raise
                    assert sha(target) == before[str(second)]
                    media_check = "locked_then_replaced"
                else:
                    media_check = "in_place"
                    try:
                        with writable:
                            writable.seek(100)
                            writable.write(altered)
                        assert sha(target) != before[str(second)]
                        assert "drive" in json.dumps(record(1, True)).lower()
                    finally:
                        target.write_bytes(original)
                    assert sha(target) == before[str(second)]
                w.call("change_media", dict(device="flop2", eject=True))
                assert "media" in json.dumps(record(1, True)).lower()
                if media_check == "locked_then_replaced":
                    changed = d / "altered.d88"
                    with changed.open("xb") as f:
                        f.write(original[:100] + altered + original[101:])
                    assert sha(changed) != before[str(second)]
                    w.call("change_media", dict(device="flop2", path=str(changed)))
                    assert "media" in json.dumps(record(1, True)).lower()
                    w.call("change_media", dict(device="flop2", eject=True))
                w.call("change_media", dict(device="flop2", path=str(second)))
                assert "media" in json.dumps(record(1, True)).lower()
        return dict(
            campaign=proof,
            windows=windows,
            loss=loss,
            media_check=media_check,
            attached=host["runtime_components"]["media"],
        )
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()
        for p, h in before.items():
            assert sha(Path(p)) == h, p


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--rompath", required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--content", type=Path)
    p.add_argument("--second", type=Path)
    p.add_argument("--expect-disk-code", action="store_true")
    p.add_argument("--binary", type=Path)
    p.add_argument("--bridge", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--start-frame", type=int, default=512)
    p.add_argument("--require-equal", action="store_true")
    args = p.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True)
    primary, second = (
        (args.content, args.second) if args.content else generated(args.output)
    )
    runs = []
    for i, frames in enumerate(([1, 1], [2]), 1):
        d = args.output / f"launch-{i}"
        r = run(args, d, primary, second, frames)
        (d / "result.json").write_text(json.dumps(r, indent=2) + "\n")
        runs.append(r)
    comp = subprocess.run(
        [
            args.bin / "emucap",
            "compare-instruction-campaigns",
            args.output / "launch-1/campaign.jsonl",
            args.output / "launch-2/campaign.jsonl",
        ],
        text=True,
        capture_output=True,
    )
    result = dict(
        runs=runs,
        equal=not comp.returncode,
        comparison=json.loads(comp.stdout)
        if not comp.returncode
        else comp.stderr.strip(),
    )
    (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    if args.require_equal:
        assert not comp.returncode, result["comparison"]


if __name__ == "__main__":
    main()
