"""Check EE/IOP/SIF same-field recording against a locally supplied stock PS2 ISO."""

import argparse
from importlib import import_module
import json
import os
from pathlib import Path
import subprocess
import tempfile
from observation_speed import Witness, free_port
from instruction_block import decoded_rows

archive = import_module("pcsx2-ee-marked")
classes = import_module("pcsx2-sif-archive").CLASSES + [
    f"ps2_{cpu}_instruction_{kind}"
    for cpu in ("ee", "iop")
    for kind in ("block", "fence")
]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("repo", "bin", "native", "bios", "iso", "output"):
        p.add_argument("--" + name, type=Path, required=name != "native")
    p.add_argument("--warmup", type=int, default=300)
    a = p.parse_args()
    title, loads = archive.title_program(a.iso)
    folder = a.output.resolve()
    folder.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="sfr-") as home:
        env = dict(
            os.environ,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=home,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PCSX2_BIOS=str(a.bios),
        )
        if a.native:
            env.update(
                EMUCAP_PCSX2_BIN=str(a.native),
                EMUCAP_PCSX2_BRIDGE_BIN=str(a.bin / "emucap-pcsx2-bridge"),
            )
        w = Witness(folder, env, binary=a.bin / "emucap-mcp")
        launch = None
        try:
            w.process.initialize()
            launch = w.call(
                "launch",
                dict(
                    system="ps2",
                    content_path=str(a.iso),
                    display=False,
                    sound=False,
                    execution_profile="pcsx2_iop_interpreter",
                ),
            )
            if w.call("status")["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})
            w.call("step", dict(unit="frames", count=a.warmup))
            ref = archive.debug(
                w,
                "record_window",
                dict(
                    origin="next_frame_boundary",
                    frames=1,
                    event_classes=classes,
                    output_root=str(folder),
                    limits={
                        "max_events": 65000,
                        "max_bytes": 1024 * 1024 * 1024,
                        "max_host_ms": 120000,
                    },
                ),
            )
            path = Path(ref["bundle_path"])
            m = json.loads((path / "manifest.json").read_bytes())
            inp = (
                json.dumps({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
                + "\n"
            )
            receipt = json.loads(
                subprocess.check_output(
                    [
                        a.bin / "emucap",
                        "verify-ps2-sif-campaign",
                        "--require-cpu-lanes",
                        "--start",
                        str(m["scope"]["f_start"]),
                        "--frames",
                        "1",
                    ],
                    input=inp,
                    text=True,
                )
            )
            assert receipt["fifo_words"] and all(
                receipt["cpu_lanes"][k]["instructions"] for k in ("ee", "iop")
            )
            regions = {}
            for e in import_module("pcsx2-ee-blocks").events(ref, classes[4]):
                for ordinal, tick, state in decoded_rows(e, 292):
                    pc = int.from_bytes(state[:4], "little")
                    for va, data in loads:
                        offset = pc - va
                        if (
                            0 <= offset <= len(data) - 4
                            and data[offset : offset + 4] == state[8:12]
                        ):
                            regions = dict(
                                pc=pc,
                                opcode=int.from_bytes(state[8:12], "little"),
                                ordinal=ordinal,
                                tick=tick,
                            )
                            break
                    if regions:
                        break
                if regions:
                    break
            assert regions, "no EE instruction matched actual executable PT_LOAD"
            report = dict(
                server=w.call("status")["server_build"],
                title=title,
                disc_sha256=m["runtime"]["content"]["sha256"],
                manifest=ref["manifest_sha256"],
                title_fetch=regions,
                receipt=receipt,
            )
            (folder / "proof.json").write_text(json.dumps(report, indent=2) + "\n")
        finally:
            try:
                if launch:
                    w.call("stop", dict(launch_id=launch["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
