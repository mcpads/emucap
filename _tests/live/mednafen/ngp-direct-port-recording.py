#!/usr/bin/env python3
"""Compare restored TLCS controller operands with their native counters, digest and guest RAM."""

import argparse
import importlib
import json
from pathlib import Path
import tempfile

saved = importlib.import_module("ngp-saved-dispatch")
standby = importlib.import_module("ngp-run-standby")
CPU = "ngp_cpu_instruction"
READ = "ngp_controller_port_read"
FENCE = "ngp_controller_port_fence"


def fixture(rom, color):
    standby.fixture(rom, False, False)
    img = bytearray(rom.read_bytes())
    img[0x23] = 0x10 if color else 0
    body = bytes.fromhex(
        "c1 b000 21 f1 1042 41 d1 b000 20 f1 1242 50 e1 af00 20 f1 1442 60 d2 004200 61 07"
    )
    img[0x300 : 0x300 + len(body)] = body
    rom.write_bytes(img)


def source(a, root, rom):
    path = root / "source" / "external.mcs"
    with saved.launch(a, root / "source", rom) as (w, _):
        saved.debug(w, "set_input", buttons=["a", "left"])
        w.call("step", dict(unit="instructions", count=2))
        w.call("save_state", dict(path=str(path)))
    declaration = saved.shadow.cli(a, "inspect-ngp-save", path, "--rom", rom)
    with saved.launch(a, root / "calibrate", rom) as (w, _):
        w.call("load_state", dict(path=str(path)))
        w.call("step", dict(unit="instructions", count=1))
        first = w.call("get_state")["restored_first_dispatch"]["alignment"]
        assert first["pc"] == declaration["pc"] and first[
            "save_sha256"
        ] == saved.file_digest(path)
    return dict(
        path=str(path),
        sha256=saved.file_digest(path),
        bytes=path.stat().st_size,
        alignment=first,
        alignment_frames=0,
    )


def events(bundle):
    for p in sorted((bundle / "events").glob("*.ndjson")):
        for line in p.open():
            e = json.loads(line)
            if e["class"] == READ:
                yield e


def campaign(a, root, rom, start, parts, schedule=None):
    offset = 0
    seen = []
    refs = []
    counts = []
    begin = start["alignment"]["source_frame"]
    with saved.launch(a, root, rom, import_root=Path(start["path"]).parent) as (w, session):
        for length in parts:
            opts = dict(
                origin="external_save_alignment"
                if not offset
                else "next_frame_boundary",
                frames=length,
                output_root=str(root),
                event_classes=[
                    "frame_boundary",
                    CPU,
                    saved.SAVE if not offset else "ngp_instruction_fence",
                    READ,
                    FENCE,
                    "frame_completed",
                ],
            )
            if not offset:
                opts["save_start"] = start
            if schedule is not None:
                entries = [
                    dict(selector=0xB0, controller_word=word)
                    for frame, word in schedule
                    if begin + offset <= frame < begin + offset + length
                ]
                opts["poll_replay"] = dict(
                    format="ngp_controller_port_replay_v1", entries=entries
                )
            bundle, ref, proof = saved.shadow.record(a, w, session, opts)
            interval = proof["ngp_controller_port"]
            counts.append(proof["instruction_records"])
            rows = list(events(bundle))
            assert (
                len(rows)
                == interval["closing"]["ordinal"] - interval["opening"]["ordinal"]
            )
            seen.extend(rows)
            refs.append(ref)
            offset += length
        ram = bytes.fromhex(
            w.call("read_memory", dict(memory_type="ram", address=0x210, length=8))[
                "hex"
            ]
        )
    index = root / "campaign.ndjson"
    index.write_text(
        "\n".join(
            json.dumps(v)
            for v in [
                dict(
                    origin="external_save_alignment",
                    f_start=begin,
                    f_end=begin + offset,
                ),
                *refs,
            ]
        )
        + "\n"
    )
    return index, seen, ram, sum(counts)


def refused(a, root, rom, start, entries, interactive=False):
    with saved.launch(a, root, rom, import_root=Path(start["path"]).parent) as (w, _):
        if interactive:
            keypad = importlib.import_module("wswan-keypad")
            debug = keypad.cursor(w, "tlcs_data_operand_read_b0")
            keypad.plan(debug, debug("read_input_polls", {}), [0xB0], [1])
        before = w.call("get_state")
        opts = dict(
            origin="external_save_alignment",
            frames=4,
            save_start=start,
            output_root=str(root),
            event_classes=[
                "frame_boundary",
                CPU,
                saved.SAVE,
                READ,
                FENCE,
                "frame_completed",
            ],
            poll_replay=dict(format="ngp_controller_port_replay_v1", entries=entries),
        )
        reply, failed = w.call_result(
            "debug",
            dict(
                operation="record_window",
                arguments=opts,
                known_capability_revision=w.call("status")["capability_revision"],
            ),
        )
        if failed:
            reason = str(reply)
        else:
            assert reply["integrity"] != "complete", reply
            manifest = json.loads(
                (Path(reply["bundle_path"]) / "manifest.json").read_bytes()
            )
            reason = str(manifest["terminal"]["reason"])
        if interactive or any(
            v["selector"] != 0xB0 or v["controller_word"] > 127 for v in entries
        ):
            after = w.call("get_state")
            assert before["processor_observation"] == after["processor_observation"]
        assert any(word in reason.lower() for word in ["replay", "poll", "selector"]), (
            reason
        )
        return reason


def run(a, root, color):
    rom = root / ("port.ngc" if color else "port.ngp")
    fixture(rom, color)
    start = source(a, root, rom)
    _, observed, _, _ = campaign(a, root / "observe", rom, start, [4])
    assert len(observed) >= 6 and [e["payload"]["width"] for e in observed] == [
        1,
        2,
        4,
    ] * (len(observed) // 3)
    schedule = [(e["frame"], [3, 20, 96][i % 3]) for i, e in enumerate(observed)]
    results = []
    for name, parts in [("split", [2, 2]), ("whole", [4])]:
        index, rows, ram, count = campaign(a, root / name, rom, start, parts, schedule)
        assert ram == bytes.fromhex("0300140000600000"), ram.hex()
        assert [(e["frame"], e["payload"]["controller_word"]) for e in rows] == schedule
        assert all(e["payload"]["replayed"] for e in rows)
        results.append((index, count))
    compare = saved.shadow.cli(
        a, "compare-instruction-campaigns", results[0][0], results[1][0]
    )
    whole = Path(json.loads(results[1][0].read_text().splitlines()[1])["bundle_path"])
    rejections = importlib.import_module("ngp-port-reseal").verify_rejections(
        a.bin / "emucap", whole
    )
    _, empty, _, _ = campaign(a, root / "empty", rom, start, [1], [])
    assert not empty
    entries = [dict(selector=0xB0, controller_word=word) for _, word in schedule]
    bad = {
        "short": entries[:-1],
        "extra": entries + entries[:1],
        "selector": [dict(selector=0xB1, controller_word=0)],
        "word": [dict(selector=0xB0, controller_word=128)],
        "interactive": entries,
    }
    reasons = {
        key: refused(
            a,
            root / ("reject-" + key),
            rom,
            start,
            plan,
            interactive=key == "interactive",
        )
        for key, plan in bad.items()
    }
    return dict(
        rows=len(observed),
        widths=[1, 2, 4],
        resealed_rejections=rejections,
        refused=reasons,
        empty_field_reads=len(empty),
        guest_ram=ram.hex(),
        instructions=count,
        digest=compare["dispatch_sha256"],
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", required=True, type=Path)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--scratch", type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory() as d:
        root = a.scratch or Path(d)
        result = {}
        for model, color in [("mono", False), ("color", True)]:
            folder = root / model
            folder.mkdir(parents=True)
            result[model] = run(a, folder, color)
        a.output.write_text(json.dumps(result, indent=2) + "\n")
