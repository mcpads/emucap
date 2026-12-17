"""Measure whole native ROM buffers after restoring the machine in a private home."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

DEVICES = {
    "msx": [
        "C-BIOS Main ROM",
        "C-BIOS Logo ROM",
        "C-BIOS Sub ROM",
        "C-BIOS MSX-MUSIC ROM",
    ],
    "msx1": ["MSX BIOS with BASIC ROM"],
    "msx2": ["MSX BIOS with BASIC ROM", "MSX Sub ROM", "Memory Mapped FDC ROM"],
    "msx2p": [
        "MSX BIOS with BASIC ROM",
        "MSX Sub ROM",
        "MSX Music ROM",
        "MSX Kanji Driver with BASIC",
        "Kanji ROM",
        "Memory Mapped FDC ROM",
        "FS-A1WSX",
    ],
}
CBIOS = [
    "cbios_main_msx2+.rom",
    "cbios_logo_msx2+.rom",
    "cbios_sub.rom",
    "cbios_music.rom",
]
CBIOS_DIGEST = "ac63f1ef07c5080005e64d012a3e086f099c84d0aea7a42d790d0869cb045e30"


def measure(args, tmp):
    session = json.loads(args.session.read_bytes())
    system = session["system"]
    machine = session["machine"]
    firmware = session["firmware"]
    source = args.session.parent.resolve() / "share/systemroms"
    share = tmp / ".openMSX/share"
    share.mkdir(parents=True)
    if firmware:
        (share / "systemroms").symlink_to(source, target_is_directory=True)
    env = dict(
        os.environ,
        HOME=str(tmp),
        OPENMSX_SYSTEM_DATA=str(args.share.resolve()),
        EMUCAP_ROM_PROBE=str(tmp),
        EMUCAP_CART=session["media"]["mounted_path"],
    )
    restore_args = "-emucap" if args.legacy else "-emucap-cart $::env(EMUCAP_CART)"
    commands = [
        "set pause on",
        "debug break",
        "set dir $::env(EMUCAP_ROM_PROBE)",
        "set save [file join $dir machine.oms]",
        "store_machine [machine] $save",
        f"set restored [restore_machine $save {restore_args}]",
        "activate_machine $restored",
        "set pause on",
        "debug break",
    ]
    for i, device in enumerate(DEVICES[system]):
        commands.extend(
            [
                f"set f [open [file join $dir {i}.rom] wb]",
                f"puts -nonewline $f [debug read_block {{{device}}} 0 [debug size {{{device}}}]]",
                "close $f",
            ]
        )
    commands.append("set f [open [file join $dir done] w]; close $f")
    script = tmp / "measure.tcl"
    script.write_text(
        "after realtime 0.05 {\nif {[catch {\n"
        + "\n".join(commands)
        + "\n} error]} {puts stderr $error}\nexit\n}\n"
    )
    subprocess.run(
        [
            args.binary.resolve(),
            "-machine",
            machine,
            "-carta",
            env["EMUCAP_CART"],
            "-command",
            "set renderer none",
            "-script",
            script,
        ],
        env=env,
        check=True,
        timeout=30,
    )
    assert (tmp / "done").is_file()
    manifest = hashlib.sha256(b"emucap-openmsx-firmware-v1\0")
    rows = []
    names = [r["canonical_name"] for r in firmware] or CBIOS
    for i, (device, name) in enumerate(zip(DEVICES[system], names, strict=True)):
        buf = (tmp / f"{i}.rom").read_bytes()
        sha = hashlib.sha1(buf).hexdigest()
        if firmware:
            assert buf == (source / name).read_bytes()
            assert sha == firmware[i]["sha1"] and len(buf) == firmware[i]["size"]
        manifest.update(
            name.encode()
            + b"\0"
            + sha.encode()
            + b"\0"
            + len(buf).to_bytes(8, "little")
        )
        rows.append(dict(device=device, name=name, size=len(buf), sha1=sha))
    assert manifest.hexdigest() == (session["firmware_manifest_sha256"] or CBIOS_DIGEST)
    return dict(
        system=system,
        machine=machine,
        roms=rows,
        firmware_manifest_sha256=manifest.hexdigest(),
        binary_sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(),
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ["binary", "share", "session"]:
        parser.add_argument("--" + key, required=True, type=Path)
    parser.add_argument(
        "--legacy", action="store_true", help="Use the 0014 -emucap restore operation"
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(measure(args, Path(tmp)), indent=2))
