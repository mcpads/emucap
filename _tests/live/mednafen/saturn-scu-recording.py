#!/usr/bin/env python3
"""Distinguish direct SCU B→C DMA from a CPU copy with the same RAM result."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from host_identity import host_environment, verify_launch
import saturn_shared_reseal
import saturn_scu_guest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import campaign_stream
from observation_speed import Witness, free_port

joint = importlib.import_module("saturn-joint-shared-window")
SERVICE = "saturn_scu_dma_transfer"
FENCE = "saturn_scu_dma_fence"
WORDS = (0xCAFE5AA5, 0x1122AABB)


def check_resealed(cli, bundle):
    reasons = {
        "source": "SCU DMA write differs from source buffer",
        "destination": "SCU DMA write differs from source buffer",
        "write": "SCU DMA write differs from source buffer",
        "relabel": "SCU DMA write differs from source buffer",
        "frontier": "SCU DMA CPU or bus frontier mismatch",
        "count": "SCU DMA endpoints require paired source and destination",
        "digest": "SCU DMA native service hash mismatch",
        "forged_pair": "SCU DMA native service hash mismatch",
    }

    def mutate(rows, kind):
        data = [r["payload"] for r in rows if r["class"] == SERVICE]
        source, write = data[:2]
        if kind in ("source", "destination"):
            write[kind] ^= 4
        elif kind == "write":
            write["word"] ^= 1
        elif kind == "forged_pair":
            source["word"] ^= 1
            write["word"] ^= 1
        elif kind == "relabel":
            write["level"] = (source["level"] + 1) % 3
        elif kind == "frontier":
            source["next_shared"] += 1
        else:
            fence = next(
                r["payload"]
                for r in rows
                if r["class"] == FENCE and r["payload"]["closing"]
            )
            if kind == "count":
                fence["reads"] += 1
            else:
                fence["native_sha256"] = "00" * 32

    return saturn_shared_reseal.reseal(cli, bundle, reasons, mutate)


def arm(a, root, fw, cue, parts, index, verifier, with_scu):
    root.mkdir()
    env = host_environment(
        a.binary,
        EMUCAP_REPO_ROOT=str(a.repo),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_SATURN_JP_BIOS=str(fw),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw.parent),
    )
    w = Witness(root, env, a.bin / "emucap-mcp")
    h = None
    try:
        w.process.initialize()
        h = w.launch_frozen("saturn", cue, media_members=["field.bin", "field.sbi"])
        verify_launch(h, a.binary)
        campaign_stream.begin(verifier, "next_frame_boundary", 0, sum(parts))
        dma = []
        accesses = []
        cpu = [0, 0]
        lookups = []
        frames = 0
        for n, count in enumerate(parts, 1):
            r = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin="next_frame_boundary",
                        frames=count,
                        event_classes=[*joint.CLASSES, SERVICE, FENCE]
                        if with_scu
                        else joint.CLASSES,
                        output_root=str(root),
                    ),
                ),
            )
            assert r["integrity"] == "complete", r
            p = Path(r["bundle_path"])
            proof = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-instruction-trace",
                        p,
                        "--manifest-sha256",
                        r["manifest_sha256"],
                    ]
                )
            )
            for f in sorted((p / "events").glob("*.ndjson")):
                for line in f.read_text().splitlines():
                    e = json.loads(line)
                    v = e["payload"]
                    if e["class"] == joint.OP:
                        cpu[v["cpu"]] += 1
                    if e["class"] == joint.BUS:
                        accesses.append(
                            tuple(v[x] for x in ("cpu", "write", "address", "value"))
                        )
                        if (
                            index == 2
                            and not v["write"]
                            and v["address"] in (0x26001040, 0x27101044)
                        ):
                            word = 0x06000000 | (v["address"] & 0xFFFFF)
                            args = [
                                a.bin / "emucap",
                                "lookup-saturn-wram-read",
                                p,
                                "--manifest-sha256",
                                r["manifest_sha256"],
                                "--ordinal",
                                str(v["ordinal"]),
                                "--address",
                            ]
                            receipt = json.loads(
                                subprocess.check_output([*args, hex(word)])
                            )
                            read = receipt["read"]
                            assert receipt["physical_address"] == word
                            assert read["cpu"] == (
                                "master" if v["cpu"] == 0 else "slave"
                            )
                            assert read["bus_ordinal"] == v["ordinal"]
                            for key in (
                                "address",
                                "owner_ordinal",
                                "owner_tick",
                                "pc",
                                "opcode",
                                "value",
                            ):
                                assert read[key] == v[key]
                            wrong = subprocess.run(
                                [*args, hex(word ^ 4)], capture_output=True
                            )
                            assert (
                                wrong.returncode and b"requested word" in wrong.stderr
                            )
                            lookups.append(receipt)
                    if e["class"] == SERVICE:
                        assert v["next_dispatch"] == sum(cpu) and v[
                            "next_shared"
                        ] == len(accesses)
                        dma.append(
                            tuple(
                                v[x]
                                for x in (
                                    "write",
                                    "level",
                                    "ordinal",
                                    "source_ordinal",
                                    "source",
                                    "destination",
                                    "word",
                                )
                            )
                        )
            if index == 2 and dma:
                check_resealed(a.bin / "emucap", p)
            counters = proof["saturn_shared"]["end"].get("scu_words")
            if with_scu:
                assert counters["reads"] + counters["writes"] == len(dma)
            else:
                assert counters is None and not dma
            frames += count
            campaign_stream.release_window(verifier, r, root, index, n, frames)
        ram = [
            w.call("read_memory", dict(memory_type="workramh", address=i, length=8))[
                "hex"
            ]
            for i in (0x1040, 0x1060)
        ]
        cache_samples = w.call(
            "read_memory", dict(memory_type="workramh", address=0x1070, length=12)
        )["hex"]
        return dict(
            dma=dma,
            accesses=accesses,
            cpu=cpu,
            ram=ram,
            cache_samples=cache_samples,
            lookups=lookups,
        )
    finally:
        try:
            if h:
                w.call("stop", dict(launch_id=h["launch_id"]))
        finally:
            w.process.close()


def case(
    a, root, trigger, cpu_copy, cache=False, level=0, partial=False, with_scu=True
):
    root.mkdir()
    fw, cue = saturn_scu_guest.build(
        root,
        trigger=trigger,
        cpu_copy=cpu_copy,
        cache_probe=cache,
        level=level,
        partial_write=partial,
    )
    with campaign_stream.compare(a.bin / "emucap") as verifier:
        split = arm(a, root / "split", fw, cue, [1, 1], 1, verifier, with_scu)
        whole = arm(a, root / "whole", fw, cue, [2], 2, verifier, with_scu)
        check = campaign_stream.finish(verifier)
    lookups = whole.pop("lookups")
    assert split.pop("lookups") == []
    assert {r["read"]["cpu"] for r in lookups} == {"master", "slave"}
    for r in lookups:
        assert r["includes_direct_scu_b_to_c"] == with_scu
        w = r["latest_observed_write"]
        if cpu_copy:
            assert w["kind"] == "sh2_uncached_mov_l" and w["cpu"] == "master"
        elif trigger and with_scu:
            assert w["kind"] == "scu_b_to_c_word" and w["level"] == level
            assert w["source"] - 0x05A00100 == r["physical_address"] - 0x06001040
        else:
            assert w is None and r["value_matches"] is None
        if w:
            assert r["value_matches"] == (
                not partial or r["physical_address"] == 0x06001044
            )
    assert split == whole
    expected = []
    if trigger and with_scu:
        for i, word in enumerate(WORDS):
            for write in (False, True):
                expected.append(
                    (
                        write,
                        level,
                        2 * i + int(write),
                        2 * i,
                        0x05A00100 + 4 * i,
                        0x06001040 + 4 * i,
                        word,
                    )
                )
    assert whole["dma"] == expected, whole
    ram = "cafe5aa51122aabb" if trigger or cpu_copy else "00" * 8
    if partial:
        ram = "da" + ram[2:]
    assert whole["ram"] == [ram, ram], whole
    assert sum(
        write and addr in (0x26001040, 0x26001044)
        for _, write, addr, _ in whole["accesses"]
    ) == (2 if cpu_copy else 0)
    if cache:
        assert whole["cache_samples"] == "0000000000000000cafe5aa5"
        assert [
            w
            for cpu, write, addr, w in whole["accesses"]
            if cpu == 0 and write and 0x26001070 <= addr <= 0x26001078
        ] == [0, 0, WORDS[0]]
    return {
        **whole,
        "word_lookups": lookups,
        "dispatch_sha256": check["dispatch_sha256"],
        "runtime": check["first"]["runtime"],
    }


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ["repo", "bin", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="saturn-scu-") as temp:
        result = {
            name: case(
                a,
                Path(temp) / name,
                t,
                c,
                cache,
                level,
                name == "byte_overwrite",
                name != "cpu_classes_only",
            )
            for name, t, c, cache, level in [
                ("dma", True, False, False, 0),
                ("dma1", True, False, False, 1),
                ("dma2", True, False, False, 2),
                ("disabled", False, False, False, 0),
                ("cpu_copy", False, True, False, 0),
                ("same_value_rewrite", True, True, False, 0),
                ("cpu_classes_only", True, False, False, 0),
                ("byte_overwrite", True, False, False, 0),
                ("cached", True, False, True, 0),
            ]
        }
    a.output.write_text(json.dumps(result, indent=2) + "\n")
