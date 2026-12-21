#!/usr/bin/env python3
"""Compare real master SH-2 + port A INTBACK archives from one field save."""
import argparse
import importlib.util
import json
from pathlib import Path
import tempfile

from saturn_save_archive import cli, runtime_identity
from saturn_intback_forgery import check as reject_forgery

spec = importlib.util.spec_from_file_location(
    "saturn_intback", Path(__file__).with_name("saturn-intback.py")
)
pad = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pad)
saved = pad.saved
EVENT = "saturn_smpc_pad_event"
FENCE = "saturn_smpc_pad_fence"


def run(a, t):
    if not a.cue:
        (t / "fixture.bin").write_bytes(bytes(300 * 2048))
        a.cue = t / "fixture.cue"
        a.cue.write_text(
            'FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
        )
        a.member = ["fixture.bin", "fixture.sbi"]
    state = t / "start.mcs"
    with saved.launch(a, t / "initial") as (w, host):
        w.speed({"mode": "unlimited"})
        w.call("step", dict(unit="frames", count=a.warmup))
        w.call("save_state", dict(path=str(state)))
        d = pad.access(w)
        p = d("read_input_polls", dict(after_sequence=0, limit=1))
        fields = []
        for i in range(2):
            saved.frame(w)
            p = pad.page(d, p["last_sequence"])
            assert len(p["entries"]) > 0
            fields.append(
                [
                    dict(
                        selector=r["selector"],
                        controller_word=([9, 14, 10, 4] if i == 0 else [5, 13, 12, 12])[
                            r["selector"]
                        ],
                    )
                    for r in p["entries"]
                ]
            )
    declaration = cli(a, "inspect-saturn-save", state)

    def capture(w, folder, plan, first, count, expected=True):
        opts = dict(
            origin="external_save_alignment" if first else "next_frame_boundary",
            frames=count,
            output_root=str(folder),
            limits=dict(max_host_ms=30000),
            event_classes=[
                "frame_boundary",
                "saturn_master_instruction",
                (
                    "saturn_master_save_fence"
                    if first
                    else "saturn_master_instruction_fence"
                ),
                EVENT,
                FENCE,
                "frame_completed",
            ],
        )
        if first:
            opts["save_start"] = declaration
        if plan is not None:
            opts["poll_replay"] = dict(
                format="saturn_intback_pad0_replay_v1", entries=plan
            )
        res, failed = w.call_result(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=opts,
            ),
        )
        if not expected:
            assert failed or res["integrity"] != "complete", res
            return res
        assert (
            not failed and res["integrity"] == "complete" and res["dropped"] == 0
        ), res
        ref = {k: res[k] for k in ("bundle_path", "manifest_sha256")}
        proof = cli(
            a,
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        return ref, proof

    results = {}
    indices = {}
    for name, parts in (("whole", [2]), ("split", [1, 1]), ("observed", [1])):
        folder = t / name
        with saved.launch(a, folder) as (w, _):
            refs = []
            proofs = []
            offset = 0
            for count in parts:
                entries = (
                    sum(fields[offset : offset + count], [])
                    if name != "observed"
                    else None
                )
                ref, proof = capture(w, folder, entries, offset == 0, count)
                assert proof["polls"] == sum(
                    len(f) for f in fields[offset : offset + count]
                )
                assert proof["replayed"] == (len(entries) if entries else 0)
                p = pad.page(pad.access(w), proof["opening_native_count"])
                report = pad.check_report(p)
                expected = [(0xFF, 0xFF), (0xEA, 0x97), (0xDC, 0x5F)][
                    0 if name == "observed" else offset + count
                ]
                assert (report["high"], report["low"]) == expected
                proofs.append(
                    {
                        k: proof[k]
                        for k in (
                            "f_start",
                            "f_end",
                            "input_stream_sha256",
                            "polls",
                            "replayed",
                        )
                    }
                    | {
                        "runtime": runtime_identity(ref),
                        "report": report,
                        "cpu_rows": proof["instruction_trace"]["instruction_records"],
                        "interval": proof["instruction_trace"]["saturn_intback"],
                    }
                )
                refs.append(ref)
                offset += count
            if name == "observed":
                badplan = [
                    dict(
                        selector=(fields[0][0]["selector"] + 1) % 4, controller_word=12
                    )
                ]
                bad = capture(w, folder, badplan, True, 1, False)
                results["negative"] = {
                    k: bad[k]
                    for k in ("integrity", "dropped", "reason", "error")
                    if k in bad
                }
            index = folder / "campaign.jsonl"
            index.write_text(
                "".join(
                    json.dumps(r) + "\n"
                    for r in [
                        dict(
                            origin="external_save_alignment",
                            f_start=proofs[0]["f_start"],
                            f_end=proofs[-1]["f_end"],
                        ),
                        *refs,
                    ]
                )
            )
            indices[name] = index
            results[name] = proofs
    first_ref = json.loads(indices["split"].read_text().splitlines()[1])
    results["forgeries"] = reject_forgery(
        a.bin / "emucap", Path(first_ref["bundle_path"]), t
    )
    c = cli(a, "compare-instruction-campaigns", indices["split"], indices["whole"])
    return dict(
        host_build=host["host_build"],
        frames=2,
        counts=list(map(len, fields)),
        dispatch_sha256=c["dispatch_sha256"],
        results=results,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=saved.ROOT / "target/release")
    p.add_argument("--bios", type=Path, required=True)
    p.add_argument("--cue", type=Path)
    p.add_argument("--member", action="append", default=[])
    p.add_argument("--warmup", type=int, default=600)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--scratch", type=Path)
    a = p.parse_args()
    for k, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, k, v.resolve())
    if a.scratch:
        a.scratch.mkdir()
        answer = run(a, a.scratch)
    else:
        with tempfile.TemporaryDirectory(prefix="ss-pad-archive-") as temp:
            answer = run(a, Path(temp))
    a.output.write_text(json.dumps(answer, indent=2) + "\n")
