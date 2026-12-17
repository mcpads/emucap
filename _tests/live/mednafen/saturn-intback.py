#!/usr/bin/env python3
"""Read native port-A INTBACK nibbles and the two completed SMPC OREG data bytes."""

import argparse
import importlib.util
import json
from pathlib import Path
import tempfile

saved_path = Path(__file__).with_name("saturn-saved-master.py")
spec = importlib.util.spec_from_file_location("saturn_saved_master", saved_path)
saved = importlib.util.module_from_spec(spec)
spec.loader.exec_module(saved)


def access(w):
    status = w.call("status")
    cap = status["input_poll_capability"]
    assert cap["boundary"] == "intback_sampled_standard_pad_bus", cap

    def debug(op, args, error=False):
        return w.call(
            "debug",
            dict(
                known_capability_revision=status["capability_revision"],
                operation=op,
                arguments=args,
            ),
            error=error,
        )

    return debug


def page(debug, after=0):
    p = debug("read_input_polls", dict(after_sequence=after))
    assert p["valid"] and not p["dropped_before_cursor"], p
    return p


def plan(debug, p, entries, error=False):
    return debug(
        "queue_input_poll_replay",
        dict(
            generation=p["generation"],
            clock_epoch=p["clock_epoch"],
            after_sequence=p["last_sequence"],
            entries=entries,
        ),
        error=error,
    )


def check_report(p):
    report = p["last_report"]
    assert report
    end = report["after_sequence"]
    rows = [r for r in p["entries"] if end - 4 < r["sequence"] <= end]
    assert [r["selector"] for r in rows] == [3, 1, 2, 0], (report, rows)
    n = [r["controller_word"] for r in rows]
    assert report["high"] == (n[1] << 4) | n[2] and report["low"] == (n[3] << 4) | (
        n[0] | 7
    ), (report, rows)
    assert report["clock"] >= rows[-1]["clock"]
    assert all(
        r["native_bus"] & 0xF0 == r["applied_bus"] & 0xF0
        and r["native_bus"] >> 5 == r["selector"]
        for r in rows
    )
    return report


def run(a, t):
    if a.cue is None:
        (t / "fixture.bin").write_bytes(bytes(300 * 2048))
        a.cue = t / "fixture.cue"
        a.cue.write_text(
            'FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
        )
        a.member = ["fixture.bin", "fixture.sbi"]
    mark = t / "frame.mcs"
    with saved.launch(a, t / "original") as (w, host):
        w.speed({"mode": "unlimited"})
        w.call("step", dict(unit="frames", count=a.warmup))
        debug = access(w)
        for wait in range(120):
            prev = debug("read_input_polls", dict(after_sequence=0, limit=1))
            w.call("save_state", dict(path=str(mark)))
            saved.frame(w)
            p = page(debug, prev["last_sequence"])
            if (
                len(p["entries"]) >= 4
                and p["last_report"]
                and p["last_report"]["after_sequence"] >= prev["last_sequence"] + 4
            ):
                break
        else:
            raise AssertionError("no complete port A INTBACK report in 120 fields")
        source = check_report(p)
        original = p["entries"]
    expected = [r["selector"] for r in original]
    results = {}
    for trial, values in (
        ("observed", None),
        ("left", [9, 14, 10, 4]),
        ("right", [5, 13, 12, 12]),
        ("mismatch", None),
    ):
        with saved.launch(a, t / trial) as (w, _):
            w.call("load_state", dict(path=str(mark)))
            d = access(w)
            initial = page(d)
            assert not initial["entries"] and initial["last_sequence"] == 0
            if trial == "mismatch":
                bad = [dict(selector=(expected[0] + 1) % 4, controller_word=12)]
                plan(d, initial, bad)
            elif values:
                plan(d, initial, [dict(selector=1, controller_word=0)], error=True)
                assert page(d) == initial
                plan(
                    d,
                    initial,
                    [dict(selector=s, controller_word=values[s]) for s in expected],
                )
            saved.frame(w)
            current = page(d)
            rows = current["entries"]
            assert [r["selector"] for r in rows] == expected
            assert [r["native_bus"] for r in rows] == [
                r["native_bus"] for r in original
            ]
            assert (
                len(rows) == current["last_sequence"]
                and current["replay_remaining"] == 0
            )
            assert current["replay_selector_mismatch"] == (trial == "mismatch")
            assert all(r["replayed"] == bool(values) for r in rows)
            if values:
                assert all(r["controller_word"] == values[r["selector"]] for r in rows)
            report = check_report(current)
            if trial == "observed":
                assert (report["high"], report["low"]) == (
                    source["high"],
                    source["low"],
                )
            results[trial] = dict(report=report, entries=rows)
    assert (results["left"]["report"]["high"], results["left"]["report"]["low"]) != (
        results["right"]["report"]["high"],
        results["right"]["report"]["low"],
    )
    return dict(
        host_build=host["host_build"],
        source_frame=a.warmup + wait,
        source_report=source,
        cases=results,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=saved.ROOT / "target/release")
    parser.add_argument("--bios", type=Path, required=True)
    parser.add_argument("--cue", type=Path)
    parser.add_argument("--member", action="append", default=[])
    parser.add_argument("--warmup", type=int, default=600)
    parser.add_argument("--output", type=Path, required=True)
    a = parser.parse_args()
    for k, v in vars(a).items():
        if isinstance(v, Path):
            setattr(a, k, v.resolve())
    with tempfile.TemporaryDirectory(prefix="saturn-intback-") as d:
        result = run(a, Path(d))
    a.output.write_text(json.dumps(result, indent=2) + "\n")
