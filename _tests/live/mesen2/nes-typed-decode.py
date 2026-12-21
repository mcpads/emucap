"""Exercise the opcode-only RP2A03 decode contract with actual mapped and RAM fetches."""

import argparse
import json
from pathlib import Path
import runpy
import struct
import subprocess
import tempfile

native = runpy.run_path(str(Path(__file__).with_name("nes-cartridge-fetch.py")))
ROOT = native["ROOT"]


def capture(args, root, label):
    if label == "firmware":
        rom = args.firmware
    else:
        rom = root / "guest.nes"
        native["fixture"](rom, label == "uxrom")
    ref = native["capture"](
        args, root / "capture", rom, [1], [0xC100], label == "uxrom"
    )[0]
    return rom, ref


def verify(args, rom, ref, generated):
    directory = Path(ref["bundle"])

    def invoke(ordinal, error=None):
        cp = subprocess.run(
            [
                args.cli,
                "verify-nes-cartridge-decode",
                directory,
                "--manifest-sha256",
                ref["manifest_sha256"],
                "--rom",
                rom,
                "--ordinal",
                str(ordinal),
            ],
            text=True,
            capture_output=True,
        )
        if error:
            assert cp.returncode and error in cp.stderr, cp.stderr
            return error
        assert not cp.returncode, cp.stderr
        return json.loads(cp.stdout)

    rows = []
    for e in native["event_stream"](directory):
        if e["class"] == native["BLOCK"]:
            rows.extend(
                struct.iter_unpack("<QQQIHBB", bytes.fromhex(e["payload"]["data"]))
            )
    i = next(
        i
        for i, r in enumerate(rows[:-1])
        if r[-1] == 1 and r[-2] in (0x78, 0xEA, 0xD8, 0x9A, 0xCA, 0x8A)
    )

    def observe(i):
        result = invoke(rows[i][0])
        assert result["selected"]["pc"] == rows[i][4]
        following = result["observed_next_opcode_fetch"]
        assert (following["ordinal"], following["pc"], following["tick"]) == (
            rows[i + 1][0],
            rows[i + 1][4],
            rows[i + 1][1],
        )
        return result

    simple = observe(i)
    assert (
        simple["static_control"]["fallthrough_pc"]
        == simple["observed_next_opcode_fetch"]["pc"]
    )
    out = {"runtime": ref["runtime"], "simple": simple}
    if generated:
        ret = next(
            i for i, r in enumerate(rows) if r[-1] and r[4] == 0x8002 and r[5] == 0x60
        )
        out["rts"] = observe(ret)
        assert out["rts"]["static_control"]["action"] == "return"
        assert out["rts"]["observed_next_opcode_fetch"]["pc"] == next(
            rows[i][4] + 3 for i in reversed(range(ret)) if rows[i][5] == 0x20
        )
        out["multi_byte_rejected"] = invoke(
            next(r[0] for r in rows if r[5] == 0x20), "needs 3 bytes"
        )
        out["ram_rejected"] = invoke(
            next(r[0] for r in rows if not r[-1]), "not serviced from PRG ROM"
        )
        out["interval_rejected"] = invoke(
            rows[-1][0] + 1, "outside NES cartridge window"
        )
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    p.add_argument(
        "--firmware", type=Path, help="Optional caller-owned NROM accessory firmware"
    )
    args = p.parse_args()
    args.binary = None
    results = {}
    with tempfile.TemporaryDirectory(prefix="rp2a03-typed-") as td:
        for label in ("nrom", "uxrom", *(["firmware"] if args.firmware else [])):
            d = Path(td) / label
            d.mkdir()
            rom, ref = capture(args, d, label)
            results[label] = verify(args, rom, ref, label != "firmware")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
