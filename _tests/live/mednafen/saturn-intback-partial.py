#!/usr/bin/env python3
"""Put a real Saturn pad transaction across fields by shortening the generated fixture's video timing."""
import argparse
import importlib.util
import json
from pathlib import Path
import tempfile
from saturn_intback_seam import reject_cross_window
from saturn_save_archive import cli, runtime_identity

spec = importlib.util.spec_from_file_location(
    "saturn_intback", Path(__file__).with_name("saturn-intback.py")
)
pad = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pad)
saved = pad.saved


def prepare(a, t):
    (t / "fixture.bin").write_bytes(bytes(300 * 2048))
    a.cue = t / "fixture.cue"
    a.cue.write_text(
        'FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
    )
    a.member = ["fixture.bin", "fixture.sbi"]
    start = t / "start.mcs"
    with saved.launch(a, t / "boot") as (w, _):
        w.speed({"mode": "unlimited"})
        w.call("step", dict(unit="frames", count=600))
        w.call("save_state", dict(path=str(start)))
        w.call("load_state", dict(path=str(start)))
        d = pad.access(w)
        saved.frame(w)
        rows = pad.page(d)["entries"]
        steps = (rows[0]["next_cpu_ordinal"] + rows[1]["next_cpu_ordinal"]) // 2
        w.call("load_state", dict(path=str(start)))
        while steps:
            n = min(steps, 5000)
            w.call("step", dict(unit="instructions", count=n))
            steps -= n
        partial = t / "partial.mcs"
        w.call("save_state", dict(path=str(partial)))
    s = saved.StateSections(partial.read_bytes())
    assert s.sections["EMUCAP-SSPAD0"]["PadStage"] == b"\1"

    def video(s, changes):
        for name, value in changes:
            prior = s.sections["VDP2"][name]
            s.sections["VDP2"][name] = value.to_bytes(
                len(prior), "big" if s.big_endian else "little"
            )

    video(s, [("VPhase", 4), ("VCounter", 253)])
    adjusted = t / "adjusted-video.mcs"
    adjusted.write_bytes(s.encode())
    with saved.launch(a, t / "park") as (w, _):
        w.call("load_state", dict(path=str(adjusted)))
        saved.frame(w)
        marked = t / "park.mcs"
        w.call("save_state", dict(path=str(marked)))
    s = saved.StateSections(marked.read_bytes())
    assert (
        s.history[:8] == b"ECHSSFRM"
        and s.sections["EMUCAP-SSPAD0"]["PadStage"] == b"\2"
    )
    video(s, [("VCounter", 253), ("HCounter", 300), ("HPhase", 0)])
    mark = t / "short-field.mcs"
    mark.write_bytes(s.encode())
    return mark


def run(a, t):
    mark = prepare(a, t)
    decl = cli(a, "inspect-saturn-save", mark)
    out = t / "archive"
    out.mkdir()
    with saved.launch(a, t / "observe") as (w, _):
        w.call("load_state", dict(path=str(mark)))
        d = pad.access(w)
        old = 0
        fields = []
        for i in range(2):
            saved.frame(w)
            p = pad.page(d, old)
            old = p["last_sequence"]
            fields.append(
                [
                    dict(
                        selector=r["selector"],
                        controller_word=[9, 14, 10, 4][r["selector"]],
                    )
                    for r in p["entries"]
                ]
            )
    assert [[e["selector"] for e in f] for f in fields] == [[2], [0]]
    indices = {}
    proofs = {}
    for name, part in [("split", [1, 1]), ("whole", [2])]:
        folder = out / name
        refs = []
        windows = []
        off = 0
        with saved.launch(a, folder, import_root=mark.parent) as (w, host):
            for count in part:
                cap = w.call("status")["capability_revision"]
                args = dict(
                    origin="next_frame_boundary" if off else "external_save_alignment",
                    output_root=str(folder),
                    frames=count,
                    event_classes=[
                        "frame_boundary",
                        "frame_completed",
                        "saturn_master_instruction",
                        (
                            "saturn_master_instruction_fence"
                            if off
                            else "saturn_master_save_fence"
                        ),
                        "saturn_smpc_pad_event",
                        "saturn_smpc_pad_fence",
                    ],
                    poll_replay=dict(
                        format="saturn_intback_pad0_replay_v1",
                        entries=sum(fields[off : off + count], []),
                    ),
                    limits=dict(max_host_ms=30000),
                )
                if not off:
                    args["save_start"] = decl
                result = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=cap,
                        arguments=args,
                    ),
                )
                assert result["integrity"] == "complete" and result["dropped"] == 0
                refs.append({k: result[k] for k in ("bundle_path", "manifest_sha256")})
                rec = cli(
                    a,
                    "verify-controller-polls",
                    result["bundle_path"],
                    "--manifest-sha256",
                    result["manifest_sha256"],
                )
                native = rec["instruction_trace"]["saturn_intback"]
                windows.append(native | {"runtime": runtime_identity(refs[-1])})
                if not off:
                    assert native["opening"]["stage"] == 2
                if name == "split" and not off:
                    assert native["closing"]["stage"] == 3
                if off or count == 2:
                    report = pad.page(pad.access(w))["last_report"]
                    assert (report["high"], report["low"]) == (0xFA, 0x9F), report
                off += count
        idx = folder / "campaign.jsonl"
        idx.write_text(
            "".join(
                json.dumps(r) + "\n"
                for r in [
                    dict(origin="external_save_alignment", f_start=0, f_end=2),
                    *refs,
                ]
            )
        )
        indices[name] = idx
        proofs[name] = windows
    c = cli(a, "compare-instruction-campaigns", indices["split"], indices["whole"])
    negative = t / "negative"
    negative.mkdir()
    return dict(
        host=host["host_build"],
        windows=proofs,
        dispatch_sha256=c["dispatch_sha256"],
        cpu_rows=c["first"]["instruction_records"],
        report=report,
        forged_successor=reject_cross_window(
            a.bin / "emucap", indices["split"], negative
        ),
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bios", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=saved.ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    for k, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, k, v.resolve())
    with tempfile.TemporaryDirectory(prefix="ss-pad-seam-") as temp:
        result = run(a, Path(temp))
    a.output.write_text(json.dumps(result, indent=2) + "\n")
