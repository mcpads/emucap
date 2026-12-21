#!/usr/bin/env python3
"""Match the first joint scheduler dispatch and keypad stream after external DS restore."""

import argparse
import copy
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from saved_scheduler import ROOT, session
from key_reads import CLASSES, CPU, READ, native, reject_mutations
from recording_copy import copy_recording

FORMAT = "nds_key_read_replay_v1"


def capture(w, folder, origin, frames, classes, **args):
    req = dict(
        operation="record_window",
        known_capability_revision=w.call("status")["capability_revision"],
        arguments=dict(
            output_root=str(folder),
            origin=origin,
            frames=frames,
            event_classes=classes,
            **args,
        ),
    )
    ref, failed = w.call_result("debug", req)
    assert not failed and ref["integrity"] == "complete", ref
    return {k: ref[k] for k in ("manifest_sha256", "bundle_path")}


def events(ref, kind):
    with (Path(ref["bundle_path"]) / "manifest.json").open() as f:
        manifest = json.load(f)
    member = next(m for m in manifest["members"] if m["role"] == "events")
    with (Path(ref["bundle_path"]) / member["path"]).open() as f:
        return [e["payload"] for line in f if (e := json.loads(line))["class"] == kind]


def run(args, root, direct):
    game = root / "keys.nds"
    native.fixture.cartridge(game, [native.guest(i) for i in range(2)])
    source = root / "source"
    path = source / "states" / "source.dst"
    with session(args, source, game) as w:
        path.parent.mkdir()
        if not direct:
            w.call("step", dict(unit="frames", count=2))
        data = w.call("save_state", dict(path=str(path)))
        classes = (
            ["frame_boundary", CPU, "nds_scheduler_launch_fence", "frame_completed"]
            if direct
            else CLASSES
        )
        origin = "launch_first_instruction" if direct else "next_frame_boundary"
        original = capture(w, source, origin, 1, classes)
        source_rows = events(original, CPU)
        row = source_rows[0]
        first = {
            k: row[k] for k in ("cpu_id", "cpu_tick", "pc", "opcode", "width", "cpsr")
        }
        first["registers"] = [row[f"r{i}"] for i in range(16)]
        next_ref = capture(w, source, "next_frame_boundary", 1, CLASSES)
        keys = [events(original, READ), events(next_ref, READ)]
        plans = [
            [
                dict(
                    selector=r["selector"],
                    controller_word=r["native_word"] ^ r["replay_mask"],
                )
                for r in frame
            ]
            for frame in keys
        ]
        saved = dict(
            path=str(path),
            bytes=data["bytes"],
            sha256=data["sha256"],
            alignment_frames=0,
            alignment=dict(
                saved_scheduler=data["saved_scheduler"], first_dispatch=first
            ),
        )
    indices = []
    for label, parts in (("observe", (1,)), ("split", (1, 1)), ("whole", (2,))):
        folder = root / label
        with session(args, folder, game, import_root=path.parent) as w:
            w.call("step", dict(unit="frames", count=1))
            refs = []
            for index, count in enumerate(parts):
                plan = plans[index] if label == "split" else plans[0] + plans[1]
                params = {} if index else dict(save_start=saved)
                if label != "observe":
                    params["poll_replay"] = dict(format=FORMAT, entries=plan)
                ref = capture(
                    w,
                    folder,
                    "next_frame_boundary" if index else "external_save_alignment",
                    count,
                    CLASSES,
                    **params,
                )
                refs.append(ref)
                rows = events(ref, READ)
                receipt = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-controller-polls",
                            ref["bundle_path"],
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                if label != "observe":
                    assert receipt["polls"] == receipt["replayed"] == len(plan)
                    assert (
                        receipt["declared_poll_replay_sha256"]
                        == hashlib.sha256(
                            json.dumps(
                                params["poll_replay"], separators=(",", ":")
                            ).encode()
                        ).hexdigest()
                    )
                    assert [(r["selector"], r["controller_word"]) for r in rows] == [
                        (e["selector"], e["controller_word"]) for e in plan
                    ]
                    if rows:
                        for cpu in (0, 1):
                            cycle = [
                                r["controller_word"] for r in rows if r["cpu_id"] == cpu
                            ]
                            size = 4 + 4 * cpu
                            ram = w.call(
                                "read_memory",
                                dict(
                                    memory_type=("arm9", "arm7")[cpu],
                                    address=native.RAM[cpu],
                                    length=size * 4,
                                ),
                            )
                            assert bytes.fromhex(ram["hex"]) == b"".join(
                                v.to_bytes(4, "little") for v in cycle[-size:]
                            )
                if label == "observe":

                    def normalized(r):
                        return {
                            k: v
                            for k, v in r.items()
                            if k not in ("ordinal", "epoch", "local_ordinal")
                        }

                    observed = events(ref, CPU)
                    assert list(map(normalized, observed[: len(source_rows)])) == list(
                        map(normalized, source_rows)
                    )
            if label == "observe":
                continue
            if label == "whole":
                reject_mutations(args.bin / "emucap", folder, refs[0])
                for key in ("first_dispatch", "saved_scheduler", "plan"):
                    altered = (
                        folder / ("changed-" + key) / Path(ref["bundle_path"]).name
                    )
                    copy_recording(ref["bundle_path"], altered)
                    manifest = altered / "manifest.json"
                    m = json.loads(manifest.read_bytes())
                    if key == "plan":
                        m["request"]["poll_replay"]["entries"][0][
                            "controller_word"
                        ] ^= 1
                    elif key == "first_dispatch":
                        m["request"]["save_start"]["alignment"][key]["pc"] ^= 4
                    else:
                        m["request"]["save_start"]["alignment"][key]["arm7_tick"] ^= 1
                    manifest.write_text(json.dumps(m, separators=(",", ":")))
                    bad = subprocess.run(
                        [
                            args.bin / "emucap",
                            "verify-controller-polls",
                            altered,
                            "--manifest-sha256",
                            hashlib.sha256(manifest.read_bytes()).hexdigest(),
                        ],
                        capture_output=True,
                    )
                    assert bad.returncode, key
            idx = folder / "campaign.jsonl"
            idx.write_text(
                "".join(
                    json.dumps(r) + "\n"
                    for r in [
                        dict(origin="external_save_alignment", f_start=1, f_end=3),
                        *refs,
                    ]
                )
            )
            indices.append(idx)
    result = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "compare-instruction-campaigns", *indices]
        )
    )
    assert result["first"]["controller_polls"]["replayed"] == sum(map(len, plans))
    with session(args, root / "reject", game, import_root=path.parent) as w:
        entries = plans[0] + plans[1]
        swapped = copy.deepcopy(entries)
        swapped[0]["selector"] ^= 0x100
        for wrong in (entries[:-1], entries + [entries[-1]], swapped):
            params = dict(
                origin="external_save_alignment",
                frames=2,
                event_classes=CLASSES,
                output_root=str(root / "reject"),
                save_start=saved,
                poll_replay=dict(format=FORMAT, entries=wrong),
            )
            ref, failed = w.call_result(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=params,
                ),
            )
            assert not failed and ref["integrity"] == "unverifiable", ref
            assert w.call("status")["state"] == "frozen"
        capture(
            w,
            root / "reject",
            "external_save_alignment",
            2,
            CLASSES,
            save_start=saved,
            poll_replay=dict(format=FORMAT, entries=entries),
        )
    print(
        "direct" if direct else "vblank",
        result["first"]["instruction_records"],
        result["first"]["controller_polls"]["polls"],
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--native", type=Path)
    p.add_argument("--repo", type=Path, default=ROOT)
    args = p.parse_args()
    for direct in (True, False):
        with tempfile.TemporaryDirectory(prefix="emucap-nds-saved-campaign-") as tmp:
            run(args, Path(tmp), direct)
