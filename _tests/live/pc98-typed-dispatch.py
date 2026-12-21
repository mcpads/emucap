#!/usr/bin/env python3
"""Check real and protected mode native i386 dispatches using the managed PC-98 backends."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from observation_speed import Witness, free_port, warmup

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def media(case, tmp, rompath):
    if case in ("mame", "flags"):
        sys.path.insert(0, str(HERE / "mame"))
        from pc98_recording import generated

        first, second = generated(tmp)
        if case == "flags":
            guest = tmp / "flags.bin"
            subprocess.run(
                ["nasm", "-f", "bin", HERE / "mame/i386_branch_flags.asm", "-o", guest],
                check=True,
            )
            with first.open("r+b") as f:
                f.write(guest.read_bytes())
        return dict(
            pc98_backend="mame", content_path=str(first), content_path2=str(second)
        ), dict(MAME_ROMPATH=rompath)
    sys.path.insert(0, str(HERE / "np2kai"))
    from hdi_ipl_fetch import generated

    disk, fw = generated(tmp)
    if case == "protected":
        code = tmp / "guest.bin"
        subprocess.run(
            ["nasm", "-f", "bin", HERE / "np2kai/i386_protected_boot.asm", "-o", code],
            check=True,
        )
        with disk.open("r+b") as f:
            f.seek(4096)
            f.write(code.read_bytes())
    return dict(
        pc98_backend="np2kai", content_path=str(disk), execution_profile="repeatable"
    ), dict(EMUCAP_NP2KAI_FIRMWARE=str(fw))


def branch_table(cli, ref, server):
    bundle = Path(ref["bundle_path"])
    selected = {}
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as f:
            for event in map(json.loads, f):
                if event["class"] != "pc98_mame_i386sx_instruction":
                    continue
                row = event["payload"]
                data = bytes.fromhex(row["instruction_bytes"])
                if (
                    len(data) == 2
                    and 0x70 <= data[0] <= 0x7F
                    and data[1] == 1
                    and row["fetched_mask"] == 3
                ):
                    selected.setdefault(
                        (data[0], row["eflags"] & 0x8C5), row["ordinal"]
                    )
    assert len(selected) == 16 * 32, (
        len(selected),
        sorted(set(op for op, _ in selected)),
    )
    command = [
        cli,
        "lookup-pc98-dispatch",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    for ordinal in selected.values():
        command.extend(["--ordinal", str(ordinal)])
    batch = json.loads(subprocess.check_output(command))
    taken = [0] * 16
    for ((op, flags), ordinal), entry in zip(
        selected.items(), batch["dispatches"], strict=True
    ):
        prediction = entry["typed"]["conditional_successor"]
        assert (
            entry["at"]["ordinal"] == ordinal
            and entry["typed"]["encoded_hex"] == f"{op:02x}01"
        )
        assert prediction["eflags"] & 0x8C5 == flags
        assert prediction["cs_eip"] == {k: entry["next"][k] for k in ("cs", "eip")}, (
            op,
            flags,
            entry,
        )
        taken[op - 0x70] += prediction["taken"]
    return dict(
        server=server,
        manifest=batch["manifest_sha256"],
        instruction_records=batch["instruction_records"],
        checked=len(selected),
        taken_counts_by_condition=taken,
    )


def check(args, path):
    options, extra = media(args.case, path, args.rompath)
    adapter = options["pc98_backend"]
    cls = (
        "pc98_np2kai_ia32_instruction"
        if adapter == "np2kai"
        else "pc98_mame_i386sx_instruction"
    )
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(path / "home"),
        EMUCAP_PORT=str(free_port()),
        **extra,
    )
    w = Witness(path, env, args.server)
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="pc98",
                start_frozen=adapter == "np2kai",
                display=False,
                sound=False,
                **options,
            ),
        )
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
            status = w.call("status")
        warmup(w, status, (512 if adapter == "mame" else 494) - status["frame"])
        status = w.call("status")
        bundles = path / "bundles"
        bundles.mkdir()
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    frames=1,
                    origin="next_frame_boundary",
                    output_root=str(bundles),
                    event_classes=[
                        "frame_boundary",
                        cls,
                        cls + "_fence",
                        "frame_completed",
                    ],
                ),
            ),
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()

    if args.case == "flags":
        return branch_table(args.cli, ref, status["server_build"])
    expected = {
        "real": ["66b878563412", "7500", "f8", "e9f7fc"],
        "protected": ["b878563412", "66b8cdab", "c3", "40", "7401", "67e301", "e2fe"],
        "mame": ["66b878563412", "f3a4", "ebe1"],
    }[args.case]
    bundle = Path(ref["bundle_path"])
    fixtures = {}
    for member in sorted((bundle / "events").glob("*.ndjson")):
        with member.open() as f:
            for event in map(json.loads, f):
                row = event["payload"]
                if event["class"] == cls:
                    encoding = row["instruction_bytes"]
                    # The protected-mode call displacement is assembler-selected.
                    if (
                        args.case == "protected"
                        and encoding.startswith("e8")
                        and len(encoding) == 10
                    ):
                        fixtures.setdefault("call", row)
                    if (
                        encoding == "e2fe"
                        and row["ecx"] == 1
                        and row["fetched_mask"] == 3
                    ):
                        fixtures.setdefault("loop-fallthrough", row)
                    if encoding == "e2fe" and row["ecx"] != 2:
                        continue
                    if encoding in expected:
                        fixtures.setdefault(encoding, row)
    assert set(expected) <= fixtures.keys(), (expected, list(fixtures))
    if args.case == "protected":
        assert "call" in fixtures
    command = [
        args.cli,
        "lookup-pc98-dispatch",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
        "--ordinal",
    ]
    results = {}
    for key, row in fixtures.items():
        p = subprocess.run(
            [*command, str(row["ordinal"])], capture_output=True, text=True
        )
        if key == "7500":
            assert (
                row["fetched_mask"] == 1 and p.returncode and "incomplete" in p.stderr
            ), p
            results[key] = dict(refusal=p.stderr.strip(), mask=row["fetched_mask"])
            continue
        assert p.returncode == 0, (p.stderr, row)
        r = json.loads(p.stdout)
        typed, n = r["typed"], r["next"]
        assert (
            n["ordinal"] == r["at"]["ordinal"] + 1
            and typed["encoded_hex"] == row["instruction_bytes"]
        )
        assert typed["profile"] == (
            "i386-code32" if args.case == "protected" else "i386-code16"
        )
        flow = typed["static_control"]
        if key in ("e9f7fc", "ebe1", "call"):
            assert flow["direct_target"] == {k: n[k] for k in ("cs", "eip")}, r
        if key == "call":
            assert (
                flow["action"] == "linked_transfer"
                and flow["return_site"]["eip"] == row["eip"] + 5
            )
        if key == "c3":
            assert flow["action"] == "return" and flow["indirect_target"]
            assert set(typed["static_accesses"]) == {"if_ss_b_clear", "if_ss_b_set"}
        if key in ("7401", "67e301", "e2fe", "loop-fallthrough"):
            prediction = typed["conditional_successor"]
            assert prediction["taken"] == (key != "loop-fallthrough")
            assert prediction["cs_eip"] == {k: n[k] for k in ("cs", "eip")}
            if key == "67e301":
                assert prediction["ecx"] == 0x10000
        if key == "40":
            assert any(
                x["register"] == "eax" and x["after"] == x["before"] + 1
                for x in r["register_changes_to_next_boundary"]
            )
        if key == "f3a4":
            assert r["rep_iterations"] > 0
        results[key] = r
    unavailable = subprocess.run(
        [*command, str(2**64 - 1)], capture_output=True, text=True
    )
    assert unavailable.returncode and "outside" in unavailable.stderr, unavailable
    if args.case == "real":
        for key in ("66b878563412", "f8"):
            at = results[key]["at"]
            hdi = json.loads(
                subprocess.check_output(
                    [
                        args.cli,
                        "lookup-np2kai-hdi-fetch",
                        bundle,
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                        "--hdi",
                        options["content_path"],
                        "--address",
                        str(at["pc"]),
                    ]
                )
            )
            cls_name = (
                "matching_all_bytes"
                if key == "66b878563412"
                else "differing_observed_bytes"
            )
            sample = hdi["locations"][cls_name]["first"]
            assert (
                sample["ordinal"] == at["ordinal"]
                and sample["instruction_bytes"] == key
            )
            assert sample["original_bytes"] == ("f9" if key == "f8" else key)
            results[key]["hdi_observation"] = sample
    return dict(
        server=status["server_build"], manifest=ref["manifest_sha256"], results=results
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "--case", choices=["real", "protected", "mame", "flags"], required=True
    )
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument("--server", type=Path, default=ROOT / "target/release/emucap-mcp")
    p.add_argument("--rompath")
    args = p.parse_args()
    if args.case in ("mame", "flags") and not args.rompath:
        p.error("the MAME case requires --rompath")
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(check(args, Path(tmp)), indent=2))
