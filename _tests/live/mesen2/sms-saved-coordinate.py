"""Verify native GG/SMS M1 phases, serialized CPU state and raw cartridge offsets with the CLI."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import zlib

from support import ROOT, default_binary

native = importlib.import_module("sms-save-first-fetch")


def check(binary, cli, work, mode, mapper, header, extra):
    work.mkdir()
    port = 0 if mode == "gg" else 0xDE
    rom = work / f"guest.{mode}"
    native.cartridge(rom, mapper == "codemasters", port)
    prg = bytearray(rom.read_bytes())
    prg[0x4000:0x4006] = prg[0xC000:0xC006]  # same opcode in a different bank
    image = bytes([0xA5]) * header + prg + bytes(extra)
    rom.write_bytes(image)
    source = native.observe(binary, rom, "capture", port)
    save = work / "entry.mss"
    data = save.read_bytes()

    def inspect(candidate, cart=rom, reason=None):
        result = subprocess.run(
            [cli, "inspect-sms-save", candidate, "--rom", cart],
            capture_output=True,
            text=True,
        )
        if reason:
            assert result.returncode and reason in result.stderr, (reason, result)
            return
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    result = inspect(save)
    first = source["before"]
    assert (result["model"], result["mapper"]) == (mode, mapper)
    assert (
        result["pc"],
        result["opcode"],
        result["clock_tick"],
        result["native_frame"],
    ) == (0x8000, 0xDB, first["tick"], first["frame"])
    assert (
        result["copier_header_bytes"],
        result["prg_offset"],
        result["content_offset"],
    ) == (header, 0xC000, header + 0xC000)
    assert result["save_sha256"] == hashlib.sha256(data).hexdigest() and result[
        "save_bytes"
    ] == len(data)
    assert result["content_sha256"] == hashlib.sha256(image).hexdigest() and result[
        "cartridge_bytes"
    ] == len(image)
    assert result["bios_sha256"] == hashlib.sha256(b"").hexdigest()
    for key in native.FIELDS[native.FIELDS.index("a") :]:
        rust_key = re.sub("[A-Z]", lambda m: "_" + m[0].lower(), key)
        assert result["registers"][rust_key] == first[key]
    phases = {}
    for line in (work / "capture-m1.tsv").read_text().splitlines():
        name, phase, count = line.split()
        phases[name] = (int(phase), int(count))
    initial = phases["before"][1]
    assert phases == dict(
        before=(1, initial),
        saved=(1, initial),
        fetch=(0, initial),
        successor=(1, initial + 1),
    ), phases

    twin = work / f"twin.{mode}"
    twin.write_bytes(image[:-1] + bytes([image[-1] ^ 1]))
    inspect(save, twin, reason="cartridge digest or length differs")
    offset = 35 + struct.unpack_from("<I", data, 31)[0]
    offset += 4 + struct.unpack_from("<I", data, offset)[0]
    assert data[offset] == 1
    payload = zlib.decompress(data[offset + 9 :])
    plain = work / "plain.mss"
    plain.write_bytes(data[:offset] + b"\0" + payload)
    assert inspect(plain)["registers"] == result["registers"]
    for field, value, reason in [
        (b"cart.prgBanks", bytes([0, 1, 1]), "mapper offset"),
        (b"emucapSms.prgOffset", struct.pack("<I", 0x4000), "mapper offset"),
        (b"emucapSms.preOpcode", b"\0", "outside the Z80 pre-opcode"),
    ]:
        tag = field + b"\0" + struct.pack("<I", len(value))
        assert payload.count(tag) == 1
        i = payload.index(tag) + len(tag)
        plain.write_bytes(
            data[:offset] + b"\0" + payload[:i] + value + payload[i + len(value) :]
        )
        inspect(plain, reason=reason)
    print(
        mode,
        mapper,
        f"raw={len(image)} header={header} offset={result['content_offset']:#x} tick={result['clock_tick']}",
        flush=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-sms-saved-coordinate-") as tmp:
        work = Path(tmp)
        src = args.binary.resolve()
        portable = work / "portable"
        shutil.copytree(src.parent, portable, symlinks=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json", portable / "settings.json"
        )
        for mode, mapper, header, extra in [
            ("gg", "sega", 0, 0),
            ("gg", "codemasters", 512, 0),
            ("sms", "sega", 512, 0),
            ("sms", "codemasters", 0, 0),
            ("sms", "sega", 0, 55),
            ("gg", "sega", 0, 56),
            ("gg", "sega", 0, 63),
        ]:
            check(
                portable / src.name,
                args.cli,
                work / f"{mode}-{mapper}-{header}-{extra}",
                mode,
                mapper,
                header,
                extra,
            )


if __name__ == "__main__":
    main()
