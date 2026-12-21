#!/usr/bin/env python3
"""Measure direct-title CPU dispatch, VI service, and requested PowerPC NAP."""

import argparse
import json
import os
import shutil
import struct
import time
import tempfile
from collections import Counter
from contextlib import nullcontext
from functools import lru_cache
from pathlib import Path
from record_window import BLOCK, FENCE, cli_json, dump, ring_rows
from instruction_breakpoints import ROOT, Witness, free_port, file_word
from launch_first import LAUNCH_FENCE
from vi_nap_guest import build, RESULT, ENTRY

import campaign_stream


def runs(data, count, ordinal, tick):
    """Most blocks hold one self-branch. Recognize only canonical unchanged rows."""
    delta_offset = 24 + 4 * 237
    cells = struct.unpack_from("<237I", data, 24)
    if (
        len(data) == delta_offset + 2 * (count - 1)
        and all(v < 128 for v in data[delta_offset::2])
        and data[delta_offset + 1 :: 2] == bytes(count - 1)
    ):
        yield ordinal, tick, cells, count
    else:
        for index, moment, state in ring_rows((data, count, ordinal, tick), 0):
            yield index, moment, state, 1


def sample(args, media, out, part, home, stream=None, campaign_id=1):
    w = Witness(
        out,
        dict(
            os.environ,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_REPO_ROOT=str(args.repo),
            EMUCAP_EMU_HOME=home,
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    refs = []
    counts = dict(vector=0, rfi=0, resumed=0, wait=0, pow_wait=0)
    pending = None
    fields = {}
    first = None
    last = None
    native = 0
    archive_bytes = 0
    started = time.monotonic()
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system=args.system,
                content_path=str(media),
                execution_profile="instruction_recording",
                start_frozen=True,
                display=False,
                sound=False,
            ),
        )
        status = w.call("status")
        assert status["launch_start"]["entry_pc"] == ENTRY, status
        wait, rfi = args.sites
        vector = 0x900 if args.decrementer else 0x500

        @lru_cache(maxsize=None)
        def image_word(pc):
            return file_word(media, pc)

        def record(frames, entry):
            return w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(
                        frames=frames,
                        origin=(
                            "launch_first_instruction"
                            if entry
                            else "next_frame_boundary"
                        ),
                        event_classes=[
                            "frame_boundary",
                            BLOCK,
                            LAUNCH_FENCE if entry else FENCE,
                            "frame_completed",
                        ],
                        output_root=str(out),
                        limits=dict(max_host_ms=120000),
                    ),
                ),
            )

        if stream:
            campaign_stream.begin(stream, "launch_first_instruction", 0, args.fields)
        for offset in range(0, args.fields, part):
            ref = record(min(part, args.fields - offset), offset == 0)
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            refs.append({k: ref[k] for k in ["bundle_path", "manifest_sha256"]})
            archive_bytes += ref["bytes"]
            for p in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
                for line in p.open():
                    event = json.loads(line)
                    if event["class"] != BLOCK:
                        continue
                    v = event["payload"]
                    data = bytes.fromhex(v["block_hex"])
                    n = v["rows"]
                    ord_ = v["ordinal"]
                    tick = event["clock"]["tick"]
                    assert native == ord_
                    native += n
                    fields[event["frame"]] = fields.get(event["frame"], 0) + n
                    for ord_, tick, c, repeats in runs(data, n, ord_, tick):
                        if first is None:
                            first = dict(pc=c[0], opcode=c[1], ordinal=ord_, tick=tick)
                        if pending is not None:
                            assert (ord_, c[0], c[4]) == (
                                pending[0],
                                pending[1],
                                pending[2],
                            ) and tick >= pending[3]
                            counts["resumed"] += 1
                            pending = None
                        if args.rearm:
                            # The guest installs its real-mode vector at an effective MEM1 alias.
                            image_pc = c[0] if c[0] >= ENTRY else c[0] | 0x80000000
                            assert c[2] == image_pc - 0x80000000
                            assert c[1] == image_word(image_pc), (ord_, c[0], c[1])
                            assert not (c[4] & 0x40000), (ord_, tick, c[0], c[4])
                        if c[0] == wait:
                            counts["wait"] += repeats
                            if c[4] & 0x40000 and c[196] & 0x400000:
                                counts["pow_wait"] += repeats
                        if c[0] == vector:
                            assert repeats == 1
                            if args.rearm:
                                assert c[10] == wait - 4, (ord_, c[10], wait)
                            counts["vector"] += 1
                            last = {
                                "vector_ordinal": ord_,
                                "vector_tick": tick,
                                "srr0": c[10],
                                "srr1": c[11],
                            }
                        if c[0] == rfi:
                            assert last and repeats == 1 and c[1] == 0x4C000064
                            assert c[10] == last["srr0"] and c[11] == last["srr1"]
                            counts["rfi"] += 1
                            last.update(rfi_ordinal=ord_, rfi_tick=tick)
                            pending = (ord_ + 1, c[10], c[11], tick)
            if stream:
                campaign_stream.release_window(
                    stream,
                    ref,
                    out,
                    campaign_id,
                    offset // part + 1,
                    min(offset + part, args.fields),
                )
        memory = w.call(
            "read_memory", dict(memory_type="main", address=RESULT, length=12)
        )
        counter, flag, returned = struct.unpack(">3I", bytes.fromhex(memory["hex"]))
        stats = dict(
            fields_with_dispatch=len(fields),
            field_dispatch_histogram=dict(
                Counter(fields.get(f, 0) for f in range(args.fields))
            ),
            records=native,
            counts=counts,
            first=first,
            last=last,
            counter=counter,
            flag=hex(flag),
            srr0=hex(returned),
            wait=hex(wait),
            event_bytes=archive_bytes,
            record_observe_seconds=time.monotonic() - started,
        )
        if args.fields <= 32:
            stats["dispatches_by_field"] = fields
        dump(out / "measured.json", stats)
        assert counts["resumed"] == counts["rfi"] == counts["vector"] == counter, stats
        if args.mask_vi:
            assert (counter, flag, returned) == (0, 0, 0), stats
        elif args.decrementer:
            assert counter > 0 and flag & 0x80000000 and returned == wait - 4, stats
        else:
            assert counter > 0 and flag & 0x90000000 == 0x90000000, stats
            assert returned in (wait - 4, wait), stats
            if args.rearm:
                assert returned == wait - 4, stats
        assert first["opcode"] == file_word(media, ENTRY)
        assert (
            first["pc"] == ENTRY
            and first["ordinal"] == 0
            and (not args.expect_spin or counts["pow_wait"] > 0)
        ), stats
        if args.rearm:
            assert counts["pow_wait"] == 0
            if args.mask_vi:
                assert len(fields) == 1 and next(iter(fields)) in (0, 1), fields
            else:
                assert counts["wait"] == counter, stats
                if not args.decrementer:
                    assert counter == args.fields // 2, stats
        if stream:
            return None, stats
        campaign = out / "campaign.jsonl"
        campaign.write_text(
            "".join(
                json.dumps(x) + "\n"
                for x in [
                    dict(
                        origin="launch_first_instruction", f_start=0, f_end=args.fields
                    ),
                    *refs,
                ]
            )
        )
        receipt = cli_json(args.bin / "emucap", "verify-instruction-campaign", campaign)
        assert receipt["instruction_records"] == native
        dump(out / "proof.json", receipt)
        return campaign, stats
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path)
    p.add_argument("--system", choices=["gamecube", "wii"], required=True)
    p.add_argument("--fields", type=int, default=4)
    p.add_argument(
        "--expect-spin",
        action="store_true",
        help="verify the older interpreter still fetches while POW is set",
    )
    p.add_argument(
        "--decrementer",
        action="store_true",
        help="mask VI and wake from decrementer underflow",
    )
    p.add_argument(
        "--rearm", action="store_true", help="request NAP again after each VI return"
    )
    p.add_argument("--keep-archives", action="store_true")
    p.add_argument("--windows", type=int, nargs="+", default=[2, 3])
    p.add_argument("--output", type=Path, required=True)
    p.add_argument(
        "--mask-vi",
        action="store_true",
        help="leave the PI video-interrupt source masked",
    )
    a = p.parse_args()
    if a.decrementer and (not a.rearm or a.mask_vi):
        p.error(
            "--decrementer requires --rearm and exclusive use of the interrupt source"
        )
    if a.expect_spin and a.rearm:
        p.error("--expect-spin measures the one-shot guest")
    a.output = a.output.resolve()
    a.repo = a.repo.resolve()
    a.bin = a.bin or a.repo / "target/release"
    a.output.mkdir(exist_ok=False)
    media = a.output / ("irq.elf" if a.system == "wii" else "irq.dol")
    a.sites = build(media, a.system == "wii", a.mask_vi, a.rearm, a.decrementer)
    runs = []
    streaming = len(a.windows) == 2 and not a.keep_archives
    with (
        campaign_stream.compare(a.bin / "emucap")
        if streaming
        else nullcontext() as stream
    ):
        for i, part in enumerate(a.windows, 1):
            out = a.output / str(part)
            out.mkdir()
            with tempfile.TemporaryDirectory(prefix="dolphin-nap-", dir=out) as home:
                runs.append(sample(a, media, out, part, home, stream, i))
        if stream:
            comparison = campaign_stream.finish(stream)
            dump(a.output / "comparison.json", comparison)
    if len(runs) == 2 and not streaming:
        comparison = cli_json(
            a.bin / "emucap", "compare-instruction-campaigns", runs[0][0], runs[1][0]
        )
        dump(a.output / "comparison.json", comparison)
    if not a.keep_archives:
        for part, (index, _) in zip(a.windows, runs):
            if index:
                for line in index.read_text().splitlines()[1:]:
                    shutil.rmtree(json.loads(line)["bundle_path"])
                index.unlink()
            for name in ("requests.jsonl", "mcp-stderr.log"):
                (a.output / str(part) / name).unlink(missing_ok=True)
    print(json.dumps([b for _, b in runs]), flush=True)


if __name__ == "__main__":
    main()
