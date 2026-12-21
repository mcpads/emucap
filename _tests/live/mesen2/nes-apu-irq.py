"""Exercise APU frame-counter IRQ assertions and acknowledgements with a generated NROM."""

import argparse
import importlib
import json
import os
from pathlib import Path
import subprocess
from support import default_binary

base = importlib.import_module("nes-irq")
FRAME_IRQ = 2


def cartridge(path):
    base.cartridge(path)
    rom = bytearray(path.read_bytes())

    def code(pc, source):
        start = 16 + pc - 0xC000
        b = bytes.fromhex(source)
        rom[start : start + len(b)] = b

    wait = "2c0220 10fb 2c0220 10fb "
    code(
        0xC200,
        "78 a940 8d1740 ad1540 ad1540 a900 8d1740 "
        + wait
        + "a940 8d1740 a900 8d1740 "
        + wait
        + "58 ea ea 78 4c00c2",
    )
    code(0xC300, "48 ad1540 ad1540 68 40")
    path.write_bytes(rom)


def validate(rows):
    assert all(
        a[0] + 1 == b[0] and all(a[i] <= b[i] for i in (1, 2, 3))
        for a, b in zip(rows, rows[1:])
    )
    visible = None
    counts = [0] * 3
    repeats = masked = acknowledged = inhibited = accepted = 0
    last_sample = None
    for r in rows:
        phase, value, after, before = r[7], r[8], r[11], r[14]
        if phase >= 15:
            assert phase <= 17 and (visible is None or (before & FRAME_IRQ) == visible)
            if phase == 15:
                assert r[6] == 0 and value in (3, 4, 5) and after == before | FRAME_IRQ
                repeats += bool(before & FRAME_IRQ)
            else:
                assert after == before & ~FRAME_IRQ
                if phase == 16:
                    assert r[6] == 0x4015
                    if value & 0x40 and before & FRAME_IRQ:
                        acknowledged += 1
                else:
                    assert r[6] == 0x4017 and value & 0x40
                    inhibited += bool(before & FRAME_IRQ)
            counts[phase - 15] += 1
            visible = after & FRAME_IRQ
        else:
            assert before == 0 and (visible is None or (after & FRAME_IRQ) == visible)
            if phase == 0:
                last_sample = r
                masked += bool(after & FRAME_IRQ and r[10] & 4 and not r[13] & 4)
            if phase == 1:
                assert last_sample and last_sample[13] & 8 and r[13] & 8
                accepted += 1
    assert all(counts) and min(repeats, masked, acknowledged, inhibited, accepted) > 0
    return dict(
        assertions=counts[0],
        status_reads=counts[1],
        inhibit_writes=counts[2],
        repeated_assertions=repeats,
        masked_samples=masked,
        active_status_clear=acknowledged,
        active_inhibit_clear=inhibited,
        hardware_acceptances=accepted,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    parser.add_argument("--output", type=Path, required=True)
    a = parser.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True)
    rom = out / "apu.nes"
    cartridge(rom)
    with (out / "native.log").open("w") as log:
        subprocess.run(
            [
                a.binary,
                "--testRunner",
                "--timeout=30",
                "--donotSaveSettings",
                "--debug.scriptWindow.allowIoOsAccess=true",
                Path(__file__).with_suffix(".lua"),
                rom,
            ],
            env=dict(
                os.environ,
                HOME=str(out),
                XDG_CONFIG_HOME=str(out),
                EMUCAP_NES_IRQ_OUT=str(out),
            ),
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=60,
            check=True,
        )
    samples = []
    epochs = []
    for i in (0, 1):
        rows = list(base.ROW.iter_unpack((out / f"rows-{i}").read_bytes()))
        a, b = [
            list(map(int, (out / f"{phase}-{i}").read_text().split()))
            for phase in ("open", "close")
        ]
        assert a[3] == b[3] and b[0] - a[0] == len(rows)
        assert rows[0][0] == a[0] and rows[-1][0] + 1 == b[0]
        for r in rows:
            assert all(a[j] <= r[k] <= b[j] for j, k in ((1, 1), (2, 3), (4, 2)))
        epochs.append(a[3])
        samples.append([(r[0] - a[0], r[1], r[2], r[3] - a[2], *r[4:]) for r in rows])
        result = validate(rows)
    assert epochs[0] < epochs[1] and samples[0] == samples[1]
    end, size = map(int, (out / "limit-close").read_text().split())
    assert end - int((out / "limit-open").read_text()) > 1 and size == base.ROW.size
    print(json.dumps(dict(rows=len(rows), epochs=epochs, **result), indent=2))


if __name__ == "__main__":
    main()
