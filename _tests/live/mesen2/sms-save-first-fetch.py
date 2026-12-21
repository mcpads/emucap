"""Compare a restored Z80 boundary, banked M1 and first input with independent cartridge runs."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from support import ROOT, default_binary

FIELDS = """addr value offset tick epoch count frame pc a flags b c d e h l
    altA altFlags altB altC altD altE altH altL ixh ixl iyh iyl i r im
    activeIrqs flagsChanged sp wz iff1 iff2 halted nmiLevel nmiPending""".split()


def cartridge(path, codemasters, port):
    image = bytearray(0x10000)
    select = (0x8000 if codemasters else 0xFFFF).to_bytes(2, "little")
    # Nonzero alternate, index and stack registers make accidental preservation visible.
    code = bytes.fromhex("f3 31e0df 01cdab d9 dd213412 fd217856")
    for bank in (3, 2):
        code += bytes([0x3E, bank, 0x32]) + select + bytes.fromhex("cd0080")
    code += bytes.fromhex("18fe")
    image[: len(code)] = code
    image[0xC000:0xC006] = bytes([0xDB, port, 0x32, 0x10, 0xC0, 0xC9])
    image[0x8000:0x8003] = bytes.fromhex("af 00 c9")
    if codemasters:
        image[0x7FE6:0x7FEA] = bytes.fromhex("0100 ffff")
    path.write_bytes(image)


def observe(binary, rom, phase, port, word=None):
    env = dict(
        os.environ,
        EMUCAP_SMS_SAVE_DIR=str(rom.parent),
        EMUCAP_SMS_SAVE_PHASE=phase,
        EMUCAP_SMS_PORT=str(port),
    )
    env.pop("EMUCAP_SMS_WORD", None)
    if word is not None:
        env["EMUCAP_SMS_WORD"] = str(word)
    subprocess.run(
        [
            binary,
            "--testRunner",
            "--timeout=12",
            "--donotSaveSettings",
            "--debug.scriptWindow.allowIoOsAccess=true",
            Path(__file__).with_suffix(".lua"),
            rom,
        ],
        env=env,
        check=True,
        timeout=25,
    )
    rows = {}
    for line in (rom.parent / f"{phase}.tsv").read_text().splitlines():
        kind, *values = line.split("\t")
        keys = {
            "ram": ["value"],
            "poll": ["port", "tick", "count", "mask", "native", "applied", "replayed"],
        }.get(kind, FIELDS)
        assert kind not in rows
        rows[kind] = dict(zip(keys, map(int, values), strict=True))
    return rows


def check(binary, work, mode, mapper):
    work.mkdir()
    port = 0 if mode == "gg" else 0xDE
    rom = work / f"bank.{mode}"
    cartridge(rom, mapper == "codemasters", port)
    original = observe(binary, rom, "capture", port)
    assert list(original) == ["before", "saved", "fetch", "successor", "poll", "ram"], (
        original
    )
    saved = original["before"]
    assert original["saved"] == saved
    assert (saved["pc"], saved["offset"], saved["value"]) == (0x8000, 0xC000, 0xDB)
    assert saved["altB"] == 0xAB and saved["iyh"] == 0x56
    native = original["poll"]
    assert native["native"] == native["applied"] == original["ram"]["value"]
    assert native["mask"] and native["port"] == port and native["replayed"] == 0
    target = native["native"] ^ native["mask"]
    for word in (None, target):
        run = observe(binary, rom, "restore", port, word)
        assert list(run) == [
            "park",
            "loaded",
            "dispatch",
            "fetch",
            "successor",
            "poll",
            "ram",
        ], run
        parked, loaded = run["park"], run["loaded"]
        assert (parked["pc"], parked["offset"], parked["value"]) == (
            0x8000,
            0x8000,
            0xAF,
        )
        assert loaded["epoch"] == parked["epoch"] + 1
        assert all(loaded[k] == saved[k] for k in FIELDS if k not in {"epoch", "count"})
        for kind in ("fetch", "successor"):
            actual, expected = run[kind], original[kind]
            assert all(
                actual[k] == expected[k]
                for k in FIELDS
                if k
                not in (
                    {"epoch", "count", "a"}
                    if kind == "successor" and word is not None
                    else {"epoch", "count"}
                )
            ), (kind, actual, expected)
        fetched, following, poll = run["fetch"], run["successor"], run["poll"]
        assert (
            fetched["offset"] == 0xC000
            and fetched["value"] == rom.read_bytes()[fetched["offset"]]
        )
        assert fetched["tick"] - saved["tick"] == 4
        assert fetched["r"] == (saved["r"] & 0x80) | ((saved["r"] + 1) & 0x7F)
        assert following["pc"] == 0x8002 and following["count"] == fetched["count"] + 1
        assert (
            poll["count"] == fetched["count"]
            and poll["tick"] == native["tick"]
            and poll["port"] == port
        )
        assert poll["replayed"] == int(word is not None)
        assert (
            following["a"]
            == run["ram"]["value"]
            == poll["applied"]
            == (native["native"] if word is None else word)
        )
    print(
        mode,
        mapper,
        "Z80 tick",
        saved["tick"],
        "M1",
        fetched["tick"],
        "port",
        poll["tick"],
        "callback",
        hex(run["dispatch"]["addr"]),
        hex(run["dispatch"]["value"]),
        "replayed",
        hex(target),
        flush=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-sms-saved-m1-") as tmp:
        work = Path(tmp)
        source = args.binary.resolve()
        portable = work / "portable"
        shutil.copytree(source.parent, portable, symlinks=True)
        shutil.copyfile(
            ROOT / "adapters/mesen2/portable-settings.json", portable / "settings.json"
        )
        for mode in ("gg", "sms"):
            for mapper in ("sega", "codemasters"):
                check(portable / source.name, work / f"{mode}-{mapper}", mode, mapper)


if __name__ == "__main__":
    main()
