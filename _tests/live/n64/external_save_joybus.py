#!/usr/bin/env python3
"""Qualify R4300 save boundaries together with committed Joybus replay and guest DMA."""

import argparse
import importlib
import sys
import hashlib
import json
from pathlib import Path
import subprocess

from external_save import session, first_boundary, read_json
from joybus_recording import CLASSES, CPU, POLL, RAM
from observation_speed import ROOT


def plan(words):
    return dict(
        format="n64_port0_poll_replay_v1",
        entries=[dict(selector=1, controller_word=word) for word in words],
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("rom", "state", "output"):
        parser.add_argument("--" + arg, type=lambda x: Path(x).resolve(), required=True)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    a = parser.parse_args()
    a.output.mkdir(parents=True)
    cli = a.bin / "emucap"
    image = a.state.read_bytes()
    media = hashlib.sha256(a.rom.read_bytes()).hexdigest()
    save = dict(
        path=str(a.state), bytes=len(image), sha256=hashlib.sha256(image).hexdigest()
    )
    word = 0xCA7D1205
    words = [word, 0x7EA9230C]

    def check(ref, expected=None):
        cmd = [
            cli,
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        ]
        if expected:
            cmd += ["--expected-replay", expected]
        return subprocess.run(cmd, text=True, capture_output=True)

    with session(a, "calibration") as (w, record, out):
        cap = w.call("status")["recording_capability"]
        assert cap["poll_replay"] == plan([])["format"] and cap[
            "poll_replay_origins"
        ] == ["external_save_alignment"]
        w.call("load_state", dict(path=str(a.state), expected_sha256=save["sha256"]))
        w.call("step", dict(unit="frames", count=1))
        zero = w.call("get_state")["restored_first_dispatch"]
        one = first_boundary(record(), media)
        starts = [
            dict(save, alignment_frames=i, alignment=boundary)
            for i, boundary in enumerate([zero, one])
        ]
        before = w.call("get_state")
        for invalid in [
            dict(plan([0]), entries=[dict(selector=2, controller_word=0)]),
            plan([0x4000]),
            plan([0x100000000]),
            plan([0] * 1025),
        ]:
            record(starts[0], classes=CLASSES, plan=invalid, error=True)
            assert before == w.call("get_state")
        bad = record(starts[0], classes=CLASSES, plan=plan([word] * 10))
        assert bad["integrity"] != "complete" and check(bad).returncode
        rev = w.call("status")["capability_revision"]

        def debug(name, params):
            return w.call(
                "debug",
                dict(operation=name, arguments=params, known_capability_revision=rev),
            )

        cursor = debug("read_input_polls", dict(limit=1))
        assert cursor["replay_remaining"] == 0
        q = dict(
            generation=cursor["generation"],
            clock_epoch=cursor["clock_epoch"],
            after_sequence=cursor["last_sequence"],
            entries=plan([word])["entries"],
        )
        queued = debug("queue_input_poll_replay", q)
        before = w.call("get_state")
        record(starts[0], classes=CLASSES, plan=plan([word]), error=True)
        assert (
            w.call("get_state") == before
            and debug("read_input_polls", dict(limit=1))["replay_id"]
            == queued["replay_id"]
        )
        debug("queue_input_poll_replay", dict(q, entries=[]))
    summary = {}
    for index, start in enumerate(starts):
        links = []
        observations = []
        for name, parts in [("split", [1, 1]), ("whole", [2])]:
            with session(a, f"align{index}-{name}") as (w, record, out):
                refs = [record(start, parts[0], classes=CLASSES, plan=plan(words))]
                refs.extend(record(frames=n, classes=CLASSES) for n in parts[1:])
                assert all(r["integrity"] == "complete" for r in refs), refs
                receipt = check(refs[0])
                assert receipt.returncode == 0, receipt.stderr
                rc = json.loads(receipt.stdout)
                assert (
                    rc["replayed"] == len(words) and rc["declared_poll_replay_sha256"]
                )
                assert first_boundary(refs[0], media) == start["alignment"]
                assert (
                    Path(refs[0]["bundle_path"]) / "initial.state"
                ).read_bytes() == image
                wrong = out / "wrong-plan.json"
                wrong.write_text(json.dumps(plan([word ^ 1, words[1]])["entries"]))
                assert check(refs[0], wrong).returncode
                if name == "split":
                    sys.path.insert(0, str(ROOT / "_tests/live/mesen2"))
                    forge = importlib.import_module(
                        "snes-poll-recording"
                    ).change_poll_counter
                    failed = check(
                        forge(
                            out,
                            refs[0],
                            "controller_word",
                            (POLL,),
                            xor_mask=0x01000000,
                        )
                    )
                    assert failed.returncode and "declared replay" in failed.stderr, (
                        failed.stderr
                    )
                rows = []
                guest_words = []
                latest_cpu = None
                for ref in refs:
                    directory = Path(ref["bundle_path"])
                    for path in sorted((directory / "events").glob("*.ndjson")):
                        with path.open() as fp:
                            for event in map(json.loads, fp):
                                if event["class"] == CPU[1]:
                                    latest_cpu = event["payload"]
                                if event["class"] == POLL:
                                    assert (
                                        latest_cpu["ordinal"] + 1
                                        == event["payload"]["next_dispatch_ordinal"]
                                    )
                                    if 0xB0091000 <= latest_cpu["pc"] < 0xB0091800:
                                        guest_words.append(
                                            event["payload"]["controller_word"]
                                        )
                                    rows.append(event)
                assert [r["payload"]["controller_word"] for r in rows[:2]] == words
                assert [r["payload"]["replay_index"] for r in rows[:2]] == [0, 1]
                assert all(not r["payload"]["replayed"] for r in rows[2:])
                rev = w.call("status")["capability_revision"]
                samples = w.call(
                    "debug",
                    dict(
                        operation="read_input_polls",
                        known_capability_revision=rev,
                        arguments=dict(
                            after_sequence=rows[0]["payload"]["sequence"]
                            - 1
                            - 2 * index
                        ),
                    ),
                )["entries"]
                prealigned, samples = samples[: 2 * index], samples[2 * index :]
                assert all(
                    not p["replayed"]
                    and p["clock_epoch"] == rc["clock_epoch"]
                    and p["next_dispatch_ordinal"] < start["alignment"]["ordinal"]
                    for p in prealigned
                )
                assert len(samples) == len(rows)
                for sample, row in zip(samples, rows, strict=True):
                    v = row["payload"]
                    assert (
                        v["sequence"],
                        v["epoch"],
                        v["next_dispatch_ordinal"],
                        row["clock"]["tick"],
                        v["controller_word"].to_bytes(4, "little"),
                    ) == (
                        sample["sequence"],
                        sample["clock_epoch"],
                        sample["next_dispatch_ordinal"],
                        sample["clock"]["value"],
                        bytes(sample["bytes"]),
                    )
                memory = bytes.fromhex(
                    w.call(
                        "read_memory",
                        dict(memory_type="rdram", address=RAM + 128, length=1024),
                    )["hex"]
                )
                guest_count = int(
                    w.call(
                        "read_memory",
                        dict(memory_type="rdram", address=RAM + 64, length=4),
                    )["hex"],
                    16,
                )
                slots = [
                    4 * (i % 256)
                    for i in range(guest_count - len(guest_words), guest_count)
                ]
                guest_readback = [
                    int.from_bytes(memory[offset : offset + 4], "little")
                    for offset in slots
                ]
                assert guest_readback == guest_words and word in guest_words
                scopes = [
                    read_json(Path(r["bundle_path"]) / "manifest.json")["scope"]
                    for r in refs
                ]
                campaign = out / "campaign.jsonl"
                campaign.write_text(
                    "".join(
                        json.dumps(x) + "\n"
                        for x in [
                            dict(
                                origin="external_save_alignment",
                                f_start=scopes[0]["f_start"],
                                f_end=scopes[-1]["f_end"],
                            ),
                            *[
                                {k: r[k] for k in ["bundle_path", "manifest_sha256"]}
                                for r in refs
                            ],
                        ]
                    )
                )
                links.append(campaign)
                observations.append(
                    dict(
                        receipt=rc,
                        prealignment_responses=len(prealigned),
                        guest_readback=guest_readback,
                        guest_slots=slots,
                        checked=len(samples),
                    )
                )
        compared = json.loads(
            subprocess.check_output([cli, "compare-instruction-campaigns", *links])
        )
        summary[index] = dict(compared=compared, observations=observations)
    (a.output / "summary.json").write_text(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
