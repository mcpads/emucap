"""Record frame-published input, guest-overwritten input RAM, and TLCS data reads."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from host_identity import (
    ROOT,
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

ENTRY = 0x200100
LOOP = 0x2001A5
CPU = "ngp_cpu_instruction"
SHADOW = "ngp_input_shadow"
FENCE = "ngp_input_shadow_fence"
CLASSES = [
    "frame_boundary",
    CPU,
    "ngp_instruction_fence",
    SHADOW,
    FENCE,
    "frame_completed",
]
MOVIE = [("a,left", 0x14), ("b,option", 0x60)]


def cartridge(path, mode):
    rom = bytearray(65536)
    rom[0x1C:0x20] = ENTRY.to_bytes(4, "little")
    rom[0x23] = mode
    rom[0x24:0x30] = b"EMUCAP INPUT"
    # Save the published byte, then install JP $2001A5 at $6F81.
    # Fetching that jump's immediate consumes $6F82 as code.
    setup = bytes.fromhex("""
        c1 826f 21  f1 0042 41
        f1 806f 00 fe  f1 816f 00 1b  f1 826f 00 a5
        f1 836f 00 01  f1 846f 00 20   1b 816f00
    """)
    # The three overlapping logical operands are byte, unaligned word and unaligned long.
    loop = bytes.fromhex("""
        c1 826f 21  f1 0142 41
        d1 816f 20  f1 0242 50
        e1 816f 20  f1 0442 60
        1b a50120
    """)
    rom[0x100 : 0x100 + len(setup)] = setup
    rom[0x1A5 : 0x1A5 + len(loop)] = loop
    path.write_bytes(rom)


def cli(args, *params):
    return json.loads(subprocess.check_output([args.bin / "emucap", *params]))


def reject_altered(args, ref):
    bundle = Path(ref["bundle_path"])
    manifest = bundle / "manifest.json"
    original = manifest.read_bytes()
    m = json.loads(original)
    member = next(v for v in m["members"] if v["role"] == "events")
    events = bundle / member["path"]
    lines = events.read_bytes().splitlines(keepends=True)
    for frame_sample, field, reason in [
        (False, "value", "native input digest"),
        (False, "pc", "owning instruction"),
        (True, "value", "publication differs from movie"),
    ]:
        i, row = next(
            (i, e)
            for i, line in enumerate(lines)
            if (e := json.loads(line))["class"] == SHADOW
            and e["payload"]["frame_sample"] == frame_sample
            and (frame_sample or e["payload"]["pc"] == LOOP)
        )
        row["payload"][field] ^= 1
        changed = json.dumps(row, separators=(",", ":")).encode() + b"\n"
        assert len(changed) == len(lines[i])
        events.write_bytes(b"".join([*lines[:i], changed, *lines[i + 1 :]]))
        member["sha256"] = file_digest(events)
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        r = subprocess.run(
            [
                args.bin / "emucap",
                "verify-instruction-trace",
                bundle,
                "--manifest-sha256",
                file_digest(manifest),
            ],
            capture_output=True,
            text=True,
        )
        assert r.returncode and reason in r.stderr, r.stderr
        row["payload"][field] ^= 1
    events.write_bytes(b"".join(lines))
    manifest.write_bytes(original)


def record(args, w, session, opts):
    rec = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=w.call("status")["capability_revision"],
            arguments=opts,
        ),
    )
    bundle = Path(rec["bundle_path"])
    assert rec["integrity"] == "complete", (bundle / "manifest.json").read_text()
    verify_bundle_host(bundle, session)
    proof = cli(
        args,
        "verify-instruction-trace",
        bundle,
        "--manifest-sha256",
        rec["manifest_sha256"],
    )
    return (
        bundle,
        dict(bundle_path=str(bundle), manifest_sha256=rec["manifest_sha256"]),
        proof,
    )


def guest_events(bundle, opening):
    m = json.loads((bundle / "manifest.json").read_bytes())
    member = next(v for v in m["members"] if v["role"] == "events")
    with (bundle / member["path"]).open() as f:
        for line in f:
            row = json.loads(line)
            if row["class"] not in (CPU, SHADOW):
                continue
            fields = row["payload"]
            del fields["epoch"]
            for key, base in [
                ("ordinal", "next_cpu_ordinal"),
                ("next_cpu_ordinal", "next_cpu_ordinal"),
                ("reads", "reads"),
                ("samples", "samples"),
            ]:
                if key in fields:
                    fields[key] -= opening[base]
            yield row["class"], row["clock"]["tick"] - opening["tick"], fields


def campaign(args, rom, folder, spans):
    folder.mkdir()
    w = Witness(
        folder,
        host_environment(
            args.binary,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        args.bin / "emucap-mcp",
    )
    refs = []
    offset = 0
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system="ngp",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(session, args.binary)
        try:
            for frames in spans:
                movie = folder / f"keys-{offset}.movie"
                movie.write_text(
                    "".join(
                        f"{i}:{name}\n"
                        for i, (name, _) in enumerate(MOVIE[offset : offset + frames])
                    )
                )
                opts = dict(
                    output_root=str(folder),
                    origin="reset_release" if not offset else "next_frame_boundary",
                    frames=frames,
                    event_classes=CLASSES,
                    input_path=str(movie),
                )
                bundle, ref, proof = record(args, w, session, opts)
                refs.append(ref)
                interval = proof["ngp_input"]
                assert (
                    interval["closing"]["samples"] - interval["opening"]["samples"]
                    == frames
                )
                m = json.loads((bundle / "manifest.json").read_text())
                member = next(v for v in m["members"] if v["role"] == "events")
                reads, samples, jump = [], [], 0
                with (bundle / member["path"]).open() as f:
                    for line in f:
                        e = json.loads(line)
                        p = e["payload"]
                        if e["class"] == CPU and p["pc"] == 0x6F81:
                            assert p["opcode"] == 0x1B
                            jump += 1
                        if e["class"] == SHADOW:
                            if p["frame_sample"]:
                                samples.append(p["value"])
                                continue
                            assert p["pc"] in (ENTRY, LOOP, LOOP + 8, LOOP + 16)
                            reads.append((p["width"], p["value"]))
                assert jump == int(offset == 0)
                assert samples == [v for _, v in MOVIE[offset : offset + frames]]
                assert {width for width, _ in reads} == {1, 2, 4} and len(reads) > 1024
                assert (
                    len(reads)
                    == interval["closing"]["reads"] - interval["opening"]["reads"]
                )
                if not offset:
                    assert reads[:4] == [
                        (1, 0x14),
                        (1, 0xA5),
                        (2, 0xA51B),
                        (4, 0x2001A51B),
                    ]
                raw = w.call(
                    "read_memory", dict(memory_type="ram", address=0x200, length=8)
                )["hex"]
                k = 0xA5 if offset + frames == 1 else 0x60
                assert bytes.fromhex(raw) == bytes(
                    [0x14, k, 0x1B, k, 0x1B, k, 1, 0x20]
                ), raw
                if frames == 1:
                    save = folder / "frame.mcs"
                    if offset == 0:
                        w.call("save_state", dict(path=str(save)))
                    else:
                        w.call("load_state", dict(path=str(save)))
                        replay, _, receipt = record(args, w, session, opts)
                        restored = receipt["ngp_input"]["opening"]
                        assert restored["epoch"] > interval["opening"]["epoch"]
                        assert all(
                            a == b
                            for a, b in zip(
                                guest_events(bundle, interval["opening"]),
                                guest_events(replay, restored),
                                strict=True,
                            )
                        )
                offset += frames
        finally:
            w.call("stop", dict(launch_id=session["launch_id"]))
    finally:
        w.process.close()
    index = folder / "index.ndjson"
    start = json.loads((Path(refs[0]["bundle_path"]) / "manifest.json").read_bytes())[
        "scope"
    ]["f_start"]
    index.write_text(
        "".join(
            json.dumps(v) + "\n"
            for v in [
                dict(origin="reset_release", f_start=start, f_end=start + offset),
                *refs,
            ]
        )
    )
    return index, refs[0]


def main(args):
    with tempfile.TemporaryDirectory() as t:
        for suffix, mode in [("ngc", 0x10), ("ngp", 0)]:
            folder = Path(t) / suffix
            folder.mkdir()
            rom = folder / f"input.{suffix}"
            cartridge(rom, mode)
            split, first = campaign(args, rom, folder / "split", [1, 1])
            whole, _ = campaign(args, rom, folder / "whole", [2])
            cli(args, "compare-instruction-campaigns", split, whole)
            proof = cli(args, "verify-instruction-campaign", whole)
            print(
                suffix,
                proof["instruction_records"],
                "instructions",
                proof["ngp_input"],
                flush=True,
            )
            reject_altered(args, first)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--binary", type=Path)
    main(parser.parse_args())
