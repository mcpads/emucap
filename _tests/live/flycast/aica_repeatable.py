#!/usr/bin/env python3
"""Read the fixed AICA profile's actual standard-controller response through guest RAM."""
import argparse
import json
import os
from pathlib import Path
import tempfile

from aica_recording import CLASSES
from instruction_clock import ENTRY, ROOT, Witness, free_port, write_elf
from maple_response import COPY, RESPONSE, vblank_guest


def run(args, tmp):
    media = tmp / "pad.elf"
    write_elf(media, vblank_guest())
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()))
    for key in ("FLYCAST_APP", "EMUCAP_EMU_HOME", "EMUCAP_FLYCAST_BUILD_HOME", "EMUCAP_FLYCAST_CONFIG"):
        env.pop(key, None)
    if args.native:
        env["FLYCAST_APP"] = str(args.native.resolve())
    w = Witness(tmp, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("dc", media, execution_profile="flycast_aica_repeatable", freeze_after_attach=True)
        st = w.call("status")
        cap = st["recording_capability"]["repeatability"]
        assert cap["profile"] == "flycast_aica_repeatable" and cap["origins"] == ["next_frame_boundary"]
        fw = st["emulator_identity"]["host_build"]["firmware_manifest"]
        assert fw["boot_rtc"] == 0x77000000 and fw["aica_input"] == "one-standard-pad-neutral;no-expansion"
        refused = w.call("debug", dict(operation="set_input", known_capability_revision=st["capability_revision"],
                            arguments=dict(port=0,buttons=["A"])), error=True)
        assert "unsupported_input" in json.dumps(refused), refused
        for _ in range(5):
            assert w.call("step", dict(unit="frames", count=8))["status"] == "completed"
        def read(offset):
            return w.call("read_memory", dict(memory_type="ram", address=(ENTRY & 0xffffff)+offset, length=16))["hex"]
        response, copy = read(RESPONSE), read(COPY)
        assert response.lower() == copy.lower() == "0800200300000001ffff000080808080", (response,copy)
        path = dict(path=str(tmp / "pad.state"))
        w.call("save_state", path)
        w.call("load_state", path)
        revision = w.call("status")["capability_revision"]
        refused = w.call("debug",dict(operation="record_window",known_capability_revision=revision,
                               arguments=dict(event_classes=CLASSES,frames=1,origin="next_frame_boundary",
                                              require_repeatable=True,output_root=str(tmp))),error=True)
        return dict(profile=cap, firmware=fw, response=response, copied_by_guest=copy, after_load=refused)
    finally:
        if launch:
            w.call("stop",dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="dc-aica-fixed-") as d:
        result = run(args,Path(d))
    args.output.write_text(json.dumps(result,indent=2)+"\n")
