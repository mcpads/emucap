"""Check VU0 microprogram effects through guest copies of VU data memory."""

import argparse
from importlib import import_module
import json
from pathlib import Path
import struct

from pcsx2_vu0_guest import EE_RESULT, SENTINEL, fixture


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "bin", "bios", "output"):
        p.add_argument("--" + key, type=Path, required=True)
    p.add_argument("--native", type=Path)
    a = p.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    game = out / "vu0.elf"
    fixture(game)
    observations = []
    with import_module("pcsx2-ee-marked").launch(
        a, out / "session", game, elf_entry=True
    ) as w:
        for fields in (1, 2):
            w.call("step", dict(unit="frames", count=fields))
            raw = w.call(
                "read_memory", dict(address=EE_RESULT, length=16, memory_type="ee")
            )
            x, y, sentinel, calls = struct.unpack("<4I", bytes.fromhex(raw["hex"]))
            assert (x, y, sentinel) == (0x123, 0x124, SENTINEL)
            assert calls > (observations[-1]["calls"] if observations else 0)
            observations.append(
                dict(advanced_fields=fields, x=x, y=y, sentinel=sentinel, calls=calls)
            )
    (out / "proof.json").write_text(json.dumps(observations, indent=2) + "\n")


if __name__ == "__main__":
    main()
