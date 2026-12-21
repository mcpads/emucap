#!/usr/bin/env python3
"""Verify decoded 68000 dispatch and fail-closed missing extensions on real Neo Geo MAME."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import neogeo_controller_recording as fixture
import neogeo_saved_dispatch as native


def check(a, tmp):
    native.ROOT = fixture.ROOT = a.repo
    (tmp / "bundles").mkdir()
    state = fixture.prepare_guest(a, tmp)
    with native.launch(a, tmp / "session") as (w, _):
        if a.expect_legacy:
            cap = w.call("status")["recording_capability"]
            assert all(
                c["id"] != "neogeo_m68k_consumed_instruction"
                for c in cap["event_classes"]
            )
        w.call("load_state", {"path": str(state)})
        native.advance(w, w.call("status")["frame"] + 1)
        ref = native.record(w, tmp / "bundles", 1)
    assert ref["integrity"] == "complete" and ref["dropped"] == 0
    bundle = Path(ref["bundle_path"])
    command = [
        a.cli,
        "lookup-neogeo-m68k-dispatch",
        bundle,
        "--manifest-sha256",
        ref["manifest_sha256"],
    ]
    branch = missing = None
    expected = 0x60CC if a.system == "neogeo_mvs" else 0x60D2
    for part in sorted((bundle / "events").glob("*.ndjson")):
        for line in part.open():
            event = json.loads(line)
            if event["class"] != native.OP:
                continue
            p = event["payload"]
            if p["opcode"] == expected and branch is None:
                branch = p["ordinal"]
            if p["opcode"] == 0x51C8 and missing is None:
                missing = p["ordinal"]
            if branch is not None and missing is not None:
                break
        if branch is not None and missing is not None:
            break
    assert branch is not None and missing is not None
    report = json.loads(subprocess.check_output([*command, "--ordinal", str(branch)]))
    (r,) = report["dispatches"]
    assert (
        r["typed"]["profile"] == "m68000"
        and r["typed"]["encoded_hex"] == f"{expected:04x}"
    )
    assert r["at"]["ordinal"] + 1 == r["next"]["ordinal"]
    assert (
        r["typed"]["static_control"]["direct_target"]["pc"]
        == r["next"]["pc"]
        == 0x100806
    )
    for ordinal, error in [
        (missing, "extension words are absent"),
        (2**64 - 1, "ordinal outside"),
    ]:
        refused = subprocess.run(
            [*command, "--ordinal", str(ordinal)], capture_output=True, text=True
        )
        assert refused.returncode and error in refused.stderr
    report["rejected_extension_ordinal"] = missing
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=native.BIOS, required=True)
    for name in ["repo", "bin", "cli", "bios", "content", "hash-dir"]:
        parser.add_argument("--" + name, type=Path, required=name != "hash-dir")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--expect-legacy", action="store_true")
    args = parser.parse_args()
    args.mode = "normal"
    with tempfile.TemporaryDirectory(prefix="neo-typed-") as tmp:
        print(json.dumps(check(args, Path(tmp)), indent=2))
