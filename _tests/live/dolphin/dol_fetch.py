#!/usr/bin/env python3
"""Check DOL file offsets and a guest-patched PPC instruction on both direct-boot systems."""

import argparse
import json
import os
import struct
import subprocess
import tempfile
from pathlib import Path

from record_window import BLOCK, ROOT, Witness, free_port
from si_guest import ENTRY, build


def guest(path, wii):
    build(path)
    image = bytearray(path.read_bytes())
    # Reuse the existing VI initialization at text[0..29], then call, patch and call again.
    pos = 256 + 29 * 4
    target = ENTRY + 0x200
    words = []

    def call():
        words.append(
            0x48000001
            | ((target - (ENTRY + (pos - 256) + 4 * len(words))) & 0x03FFFFFC)
        )

    call()
    words.extend(
        [
            0x3CE08000,
            0x60E73300,
            0x3D003920,
            0x61080009,
            0x91070000,
            0x7C0038AC,
            0x7C0004AC,
            0x7C003FAC,
            0x7C0004AC,
            0x4C00012C,
        ]
    )
    # r7 = 0x80003300, r8 = "li r9,9". DCBF, SYNC, ICBI, SYNC, ISYNC.
    call()
    words.append(0x48000000)
    image.extend(bytes(256 + 0x220 - len(image)))
    struct.pack_into(f">{len(words)}I", image, pos, *words)
    struct.pack_into(
        ">3I",
        image,
        256 + 0x200,
        0x39200007,
        0x4E800020,
        0x7C13FBA6 if wii else 0x60000000,
    )
    struct.pack_into(">I", image, 0x90, 0x20C)
    path.write_bytes(image)


def run(directory, binaries, system):
    content = directory / f"{system}.dol"
    guest(content, system == "wii")
    w = Witness(
        directory,
        dict(
            os.environ,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_EMU_HOME=str(directory / "home"),
        ),
        binaries / "emucap-mcp",
    )
    session = None
    try:
        w.process.initialize()
        session = w.launch_frozen(
            system, content, execution_profile="instruction_recording"
        )
        st = w.call("status")
        assert st["launch_start"]["entry_pc"] == ENTRY
        results = []
        for i in range(3):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=st["capability_revision"],
                    arguments=dict(
                        frames=1,
                        origin="next_frame_boundary"
                        if i
                        else "launch_first_instruction",
                        event_classes=[
                            "frame_boundary",
                            BLOCK,
                            "dolphin_ppc_instruction_fence"
                            if i
                            else "dolphin_ppc_launch_fence",
                            "frame_completed",
                        ],
                        output_root=str(directory),
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            p = subprocess.run(
                [
                    binaries / "emucap",
                    "lookup-dolphin-dol-fetch",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                    "--address",
                    hex(ENTRY + 0x200),
                    "--dol",
                    content,
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            r = json.loads(p.stdout)
            results.append(r)
            if r["selected_dispatches"]:
                break
        assert r["selected_dispatches"] == 2 and len(r["locations"]) == 1, r
        loc = r["locations"][0]
        assert loc["file_offset"] == 0x300 and loc["physical_address"] == 0x3300, loc
        assert loc["original_opcode"] == loc["matched"]["first"]["opcode"] == 0x39200007
        assert (
            loc["differed"]["first"]["opcode"] == 0x39200009
            and loc["matched"]["count"] == loc["differed"]["count"] == 1
        )
        def typed(pc, ordinal, reject=False):
            cmd = [binaries / "emucap", "lookup-dolphin-dol-fetch", ref["bundle_path"],
                   "--manifest-sha256", ref["manifest_sha256"], "--address", hex(pc),
                   "--dol", content, "--typed-ordinal", str(ordinal)]
            response = subprocess.run(cmd, capture_output=True, text=True)
            if reject:
                assert response.returncode and "no PPC dispatch" in response.stderr
                return
            assert response.returncode == 0, response.stderr
            return json.loads(response.stdout)["typed_dispatch"]

        callee = ENTRY + 0x200
        original_ordinal = loc["matched"]["first"]["ordinal"]
        changed_ordinal = loc["differed"]["first"]["ordinal"]
        call_pc = ENTRY + 29 * 4
        call = typed(call_pc, original_ordinal - 1)
        assert call["control_action"] == "linked_transfer"
        assert call["direct_target_pc"] == call["next_native_dispatch"]["pc"] == callee
        assert call["return_site_pc"] == call_pc + 4
        assert call["profile"] == ("powerpc-750cl" if system == "wii" else "powerpc-gekko")
        assert call["pvr"] == (0x87102 if system == "wii" else 0x83214)
        assert call["static_accesses"]
        original = typed(callee, original_ordinal)
        changed = typed(callee, changed_ordinal)
        assert original["media_relation"] == "matches_dol"
        assert changed["media_relation"] == "differs_from_dol"
        assert original["compared_dol_offset"] == changed["compared_dol_offset"] == 0x300
        assert original["bytes_be"] == [0x39, 0x20, 0, 7]
        assert changed["bytes_be"] == [0x39, 0x20, 0, 9]
        assert original["fallthrough_pc"] == changed["next_native_dispatch"]["pc"] == callee + 4
        ret = typed(callee + 4, original_ordinal + 1)
        assert ret["indirect_target"] == "LinkRegister"
        assert ret["lr"] == ret["next_native_dispatch"]["pc"] == call_pc + 4
        typed(call_pc, original_ordinal, reject=True)
        return dict(server=st["server_build"], windows=results, call=call,
                    original=original, changed=changed, returned=ret)
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--system", choices=["gamecube", "wii"], required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-dol-") as tmp:
        print(json.dumps(run(Path(tmp), args.bin.resolve(), args.system), indent=2))
