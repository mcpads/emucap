#!/usr/bin/env python3
"""Qualify the Madou Saturn sound driver through actual MC68000 fetch and read-only RAM snapshots."""

import argparse
from collections import Counter
import hashlib
import importlib
import json
from pathlib import Path
import struct
from collections import deque
import subprocess
import sys
import tempfile

from host_identity import file_digest, host_environment, verify_launch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import Witness, free_port, warmup

probe = importlib.import_module("saturn-sound-m68k")
archive = importlib.import_module("saturn-sound-archive")
CUE_SHA = "ca82ae2d2460b5ce32fbd34ea6489056a91b1b47cbe954095068baf99e66f04f"
TRACK_SHA = "c2f174280295ea3e992cfd8bfc04b474caf4ee017c3c4aa8896b85e3ff96e904"
BIOS_SHA = "dcfef4b99605f872b6c3b6d05c045385cdea3d1b702906a0ed930df7bcb7deac"
START = 850


def extent(track, lba, size):
    data = bytearray()
    while len(data) < size:
        track.seek(2352 * lba)
        sector = track.read(2352)
        assert (
            len(sector) == 2352
            and sector[:12] == b"\x00" + b"\xff" * 10 + b"\x00"
            and sector[15] == 1
        )
        data.extend(sector[16:2064])
        lba += 1
    return bytes(data[:size])


def location(record):
    address, length = (int.from_bytes(record[i : i + 4], "little") for i in (2, 10))
    assert address == int.from_bytes(record[6:10], "big") and length == int.from_bytes(
        record[14:18], "big"
    )
    return address, length


def disc_driver(cue):
    assert file_digest(cue) == CUE_SHA
    image = cue.with_name("Madou_Monogatari_JAP.bin")
    assert file_digest(image) == TRACK_SHA
    with image.open("rb") as f:
        pvd = extent(f, 16, 2048)
        assert pvd[:7] == b"\x01CD001\x01"
        directory = extent(f, *location(pvd[156:]))
        i = 0
        matches = []
        while i < len(directory):
            n = directory[i]
            if n == 0:
                i = (i // 2048 + 1) * 2048
                continue
            entry = directory[i : i + n]
            i += n
            if entry[33 : 33 + entry[32]].split(b";")[0] == b"SDDRVSA.TSK":
                assert not (entry[25] & 0x82)
                matches.append(location(entry))
        assert matches == [(9337, 25190)], matches
        return extent(f, *matches[0])


def ram(w, size):
    return b"".join(
        bytes.fromhex(
            w.call(
                "read_memory",
                dict(memory_type="scspram", address=i, length=min(1024, size - i)),
            )["hex"]
        )
        for i in range(0, size, 1024)
    )


def evidence(a, root, driver, parts):
    root.mkdir()
    env = host_environment(
        None,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(a.bios.parent),
        EMUCAP_SATURN_JP_BIOS=str(a.bios),
    )
    w = Witness(root, env, a.bin / "emucap-mcp")
    h = None
    try:
        w.process.initialize()
        plan = w.call("launch_plan", dict(system="saturn", content_path=str(a.cue)))
        members = plan["next_action"]["then_call"]["arguments"][
            "indirect_media_approval"
        ]["members"]
        h = w.launch_frozen("saturn", a.cue, media_members=members)
        verify_launch(h, None)
        w.speed(dict(mode="unlimited"))
        status = w.call("status")
        warmup(w, status, 670)
        earlier = probe.snapshot(w, 1)["rows"][0]
        early_ram = ram(w, len(driver))
        early_block = bytes.fromhex(
            w.call(
                "read_memory",
                dict(memory_type="scspram", address=earlier["pc"], length=48),
            )["hex"]
        )
        assert (
            int.from_bytes(early_block[:2], "big") == earlier["opcode"]
            and early_block not in driver
        )
        warmup(w, status, START - 670)
        pre = ram(w, len(driver))
        refs = []
        counts = Counter()
        pcs = Counter()
        matched = Counter()
        anchors = {}
        sha = hashlib.sha256()
        n = 0
        before = probe.snapshot(w, 1)
        previous = before
        for frames in parts:
            r = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary",
                        frames=frames,
                        event_classes=archive.CLASSES,
                        output_root=str(root),
                    ),
                ),
            )
            assert r["integrity"] == "complete" and r["dropped"] == 0, r
            bundle = Path(r["bundle_path"])
            proof = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        bundle,
                        "--manifest-sha256",
                        r["manifest_sha256"],
                    ]
                )
            )
            after = probe.snapshot(w)
            assert proof["instruction_records"] == after["next"] - previous["next"] > 0
            assert (
                proof["saturn_sound"]["start"]["tick"] == previous["tick"]
                and proof["saturn_sound"]["end"]["tick"] == after["tick"]
            )
            tail = deque(maxlen=after["capacity"])
            for f in sorted((bundle / "events").glob("*.ndjson")):
                with f.open() as stream:
                    for line in stream:
                        e = json.loads(line)
                        p = e["payload"]
                        if e["class"] != archive.OP:
                            continue
                        pc, op = p["pc"], p["opcode"]
                        n += 1
                        pcs[pc] += 1
                        assert p["ordinal"] == before["next"] + n - 1
                        tail.append((p["ordinal"], e["clock"]["tick"], pc, op))
                        sha.update(
                            struct.pack(
                                "<QQIHH",
                                p["ordinal"],
                                e["clock"]["tick"],
                                pc,
                                op,
                                p["sr"],
                            )
                        )
                        if pc + 2 > len(driver):
                            counts["outside_file_range"] += 1
                            continue
                        if int.from_bytes(driver[pc : pc + 2], "big") != op:
                            counts["different_opcode"] += 1
                            continue
                        counts["matching_opcode"] += 1
                        matched[pc] += 1
                        if pc not in anchors:
                            start = max(0, min(pc - 16, len(driver) - 48))
                            context = driver[start : start + 48]
                            anchors[pc] = (
                                start,
                                driver.find(context) == driver.rfind(context) == start
                                and pre[start : start + 48] == context,
                            )
            assert list(tail) == [
                (x["ordinal"], x["tick"], x["pc"], x["opcode"]) for x in after["rows"]
            ]
            refs.append({k: r[k] for k in ("bundle_path", "manifest_sha256")})
            previous = after
        post = ram(w, len(driver))
        bound = [
            pc
            for pc, (start, unique) in anchors.items()
            if unique and post[start : start + 48] == driver[start : start + 48]
        ]
        trusted = sum(matched[pc] for pc in bound)
        assert trusted == n == 23642 and len(bound) == len(pcs) == 155
        changed = sum(early_ram[pc : pc + 2] != driver[pc : pc + 2] for pc in bound)
        assert changed > 0
        refs.insert(
            0,
            dict(origin="next_frame_boundary", f_start=START, f_end=START + sum(parts)),
        )
        index = root / "campaign.jsonl"
        index.write_text("".join(json.dumps(x) + "\n" for x in refs))
        c = json.loads(
            subprocess.check_output(
                [a.bin / "emucap", "verify-instruction-campaign", index]
            )
        )
        assert c["instruction_records"] == n
        assert (
            c["runtime"]["content"]["sha256"]
            == "a81aec8d61ddd1d57bdeed3a4d2fcd9799de2bbc1e03506a8f54970219c2fcb9"
        )
        result = dict(
            changed_opcode_addresses_since_670=changed,
            launch_id=h["launch_id"],
            runtime=c["runtime"],
            native=c["saturn_sound"],
            count=n,
            classifications=counts,
            unique_pcs=len(pcs),
            unique_context_pcs=len(bound),
            unique_context_rows=trusted,
            location_sha256=sha.hexdigest(),
            earlier=dict(
                field=670,
                pc=earlier["pc"],
                opcode=earlier["opcode"],
                matches_file=False,
            ),
            ram_sha256=[hashlib.sha256(v).hexdigest() for v in (pre, post)],
            examples=[
                dict(
                    pc=pc,
                    file_offset=pc,
                    raw_track_offset=(9337 + pc // 2048) * 2352 + 16 + pc % 2048,
                    opcode=int.from_bytes(driver[pc : pc + 2], "big"),
                    visits=pcs[pc],
                )
                for pc in sorted(bound, key=pcs.get, reverse=True)[:3]
            ],
        )
        return index, result
    finally:
        if h:
            w.call("stop", dict(launch_id=h["launch_id"]))
        w.process.close()


def disc_contexts(cue, driver, examples):
    # The hash-pinned CUE places track 2 INDEX 01 at 12:44:18. Search the
    # preceding data sectors as a contiguous cooked image, including seams.
    sectors = (12 * 60 + 44) * 75 + 18
    track = bytearray()
    with cue.with_name("Madou_Monogatari_JAP.bin").open("rb") as f:
        for _ in range(sectors):
            sector = f.read(2352)
            assert len(sector) == 2352
            if sector[:12] == b"\x00" + b"\xff" * 10 + b"\x00" and sector[15] == 1:
                track.extend(sector[16:2064])
            else:
                # Preserve absolute LBA and exclude the trailing gap.
                assert sector == bytes(2352)
                track.extend(bytes(2048))
    for item in examples:
        start = item["file_offset"] - 16
        context = driver[start : start + 48]
        offset = 9337 * 2048 + start
        assert track.find(context) == track.rfind(context) == offset
    return sectors


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "bin", "cue", "bios", "output"):
        p.add_argument("--" + key, type=Path, required=True)
    a = p.parse_args()
    assert file_digest(a.bios) == BIOS_SHA
    driver = disc_driver(a.cue)
    with tempfile.TemporaryDirectory(prefix="emucap-saturn-retail-sound-") as tmp:
        root = Path(tmp)
        index1, split = evidence(a, root / "split", driver, [1, 1])
        index2, whole = evidence(a, root / "whole", driver, [2])
        strict = json.loads(
            subprocess.check_output(
                [a.bin / "emucap", "compare-instruction-campaigns", index1, index2]
            )
        )
        assert split["launch_id"] != whole["launch_id"]
        for k in (
            "classifications",
            "changed_opcode_addresses_since_670",
            "native",
            "count",
            "location_sha256",
            "examples",
            "ram_sha256",
        ):
            assert split[k] == whole[k], (k, split[k], whole[k])
        result = dict(
            scanned_data_track_sectors=disc_contexts(a.cue, driver, whole["examples"]),
            cue_sha256=CUE_SHA,
            track_sha256=TRACK_SHA,
            bios_sha256=BIOS_SHA,
            driver_sha256=hashlib.sha256(driver).hexdigest(),
            file="SDDRVSA.TSK",
            lba=9337,
            bytes=len(driver),
            f_start=START,
            f_end=START + 2,
            dispatch_sha256=strict["dispatch_sha256"],
            split=split,
            whole=whole,
        )
        a.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
