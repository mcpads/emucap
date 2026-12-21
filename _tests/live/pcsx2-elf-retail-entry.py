"""Cross-check a retail BOOT2 member's loader entry and the ordinary ISO profile."""

import argparse
import hashlib
from importlib import import_module
import json
from pathlib import Path
import shutil
import struct
import subprocess

archive = import_module("pcsx2-ee-marked")
entry = import_module("pcsx2-elf-entry")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("repo", "bin", "bios", "output", "iso"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--native", type=Path)
    a = parser.parse_args()
    a.output.mkdir()
    name, raw = archive.title_elf(a.iso)
    elf = a.output / "boot2.elf"
    elf.write_bytes(raw)
    result = {}
    with archive.launch(a, a.output / "iso", a.iso) as w:
        s = w.call("status")
        result["ordinary_iso"] = dict(
            origins=s["recording_capability"]["origins"],
            pc=w.call("get_state")["state"]["cpu.pc"],
        )
        assert "launch_first_instruction" not in result["ordinary_iso"]["origins"]
    with archive.launch(a, a.output / "entry", elf, elf_entry=True) as w:
        edge = w.call("status")["launch_start"]
        assert edge["pc"] == struct.unpack_from("<I", raw, 24)[0]
        ref = archive.debug(
            w,
            "record_window",
            dict(
                frames=1,
                origin="launch_first_instruction",
                event_classes=[
                    "frame_boundary",
                    archive.BLOCK,
                    entry.FENCE,
                    "frame_completed",
                ],
                output_root=str(a.output),
                limits=dict(max_host_ms=120000),
            ),
        )
        assert ref["integrity"] == "complete"
        args = [ref["bundle_path"], "--manifest-sha256", ref["manifest_sha256"]]

        def read(command, *extra):
            return json.loads(
                subprocess.check_output([a.bin / "emucap", command, *args, *extra])
            )

        lookup = read(
            "lookup-ps2-elf-fetch", "--elf", elf, "--address", hex(edge["pc"]),
            "--typed-ordinal", str(edge["ordinal"])
        )
        assert (
            lookup["matched"]["count"]
            and lookup["nominal_load"]["original_opcode"] == edge["opcode"]
        )
        typed = lookup["typed_dispatch"]
        assert typed["instruction_bytes"] == list(edge["opcode"].to_bytes(4, "little"))
        assert typed["at"]["tick"] == edge["tick"] and typed["media_relation"] == "matches_load_image"
        checked = read("verify-instruction-trace")
        result["direct_elf"] = dict(
            name=name,
            edge=edge,
            rows=checked["instruction_records"],
            source=lookup["nominal_load"],
            typed_entry=typed,
            elf_sha256=hashlib.sha256(raw).hexdigest(),
            manifest_sha256=ref["manifest_sha256"],
        )
    (a.output / "proof.json").write_text(json.dumps(result, indent=2) + "\n")
    shutil.rmtree(ref["bundle_path"])
    elf.unlink()


if __name__ == "__main__":
    main()
