"""Compare ordinary TLCS dispatch after loading the same pre-standby raw state on both builds."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
from host_identity import file_digest, host_environment, verify_bundle_host

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

FIXTURE = runpy.run_path(str(Path(__file__).with_name("ngp-instruction-recording.py")))[
    "write_cartridge"
]
OLD = "a76b79317dadda58e3f53feade4c0f401133f9a65de084c7ca8d4a92ce269161"


def run(args, rom, save, legacy):
    out = args.output / ("old" if legacy else "new")
    out.mkdir()
    binary = args.previous if legacy else args.binary
    w = Witness(
        out,
        host_environment(
            binary,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(out / "home"),
            EMUCAP_REPO_ROOT=str(args.previous_repo if legacy else args.repo),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("ngp", rom)
        native = launch["host_build"]
        assert (
            file_digest(binary) == native["binary_sha256"]
            and (native["patchset_sha256"] == OLD) == legacy
        )
        if legacy:
            w.call("step", dict(unit="frames", count=1))
            w.call("save_state", dict(path=str(save)))
        w.call("load_state", dict(path=str(save)))
        rev = w.call("status")["capability_revision"]
        cap = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=rev,
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=1,
                    event_classes=[
                        "frame_boundary",
                        "ngp_cpu_instruction",
                        "ngp_instruction_fence",
                        "frame_completed",
                    ],
                    output_root=str(out),
                ),
            ),
        )
        path = Path(cap["bundle_path"])
        verify_bundle_host(path, launch)
        checked = json.loads(
            subprocess.check_output(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    path,
                    "--manifest-sha256",
                    cap["manifest_sha256"],
                ]
            )
        )
        sha = hashlib.sha256()
        for part in sorted((path / "events").glob("*.ndjson")):
            for line in part.open():
                e = json.loads(line)
                if e["class"] != "ngp_cpu_instruction":
                    continue
                payload = e["payload"]
                del payload["epoch"]
                sha.update(
                    json.dumps(
                        [e["clock"]["tick"], payload],
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode()
                    + b"\n"
                )
        return dict(
            host=native, rows=checked["instruction_records"], sha256=sha.hexdigest()
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("previous", "previous-repo", "binary", "bin", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    a = p.parse_args()
    a.output.mkdir()
    rom = a.output / "bank.ngc"
    save = a.output / "legacy.mcs"
    FIXTURE(rom)
    before = run(a, rom, save, True)
    after = run(a, rom, save, False)
    assert before["rows"] == after["rows"] > 0 and before["sha256"] == after["sha256"]
    (a.output / "proof.json").write_text(
        json.dumps(
            dict(old=before, new=after, state_sha256=file_digest(save)), indent=2
        )
        + "\n"
    )
    for name in ("old", "new"):
        shutil.rmtree(a.output / name)
