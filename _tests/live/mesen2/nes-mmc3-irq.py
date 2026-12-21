"""Measure mapper-4 counter/CPU IRQ observations without an additional native patch."""

from collections import Counter
from typing import NamedTuple
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
from support import default_binary

ROW = struct.Struct("<QQQQHHH8B")


def cartridge(out):
    prg = bytearray([0xEA] * 0x8000)
    pc = 0xE000
    markers = {}

    def code(s):
        nonlocal pc
        b = bytes.fromhex(s)
        i = pc - 0x8000
        prg[i : i + len(b)] = b
        pc += len(b)

    def mark(label):
        markers[label] = pc
        code("ea")

    def addr(high):
        code(("a910" if high else "a900") + " 8d0620 a900 8d0620 ea ea ea ea")

    code("78 d8 a2ff 9a a900 8d0020 8d0120 a940 8d1740 a900 8d1540 4c00e1")
    pc = 0xE100
    mark("start")
    code("78 a900 8d0120 8d00e0 8510 2c0220 a902 8d00c0 8d01c0 8d01e0")
    mark("armed")
    for s, high in [
        ("low1", False),
        ("high1", True),
        ("held", True),
        ("low2", False),
        ("high2", True),
        ("low3", False),
        ("high3", True),
    ]:
        addr(high)
        mark(s)
    code("58 ea ea 78")
    mark("acknowledged")
    for n in range(1, 4):
        addr(False)
        addr(True)
        mark("disabled" + str(n))
    code("a900 8d00c0 8d01c0 8d01e0")
    addr(False)
    addr(True)
    mark("zero")
    code("a900 8d00e0 8d01e0")
    addr(False)
    addr(True)
    mark("reassert")
    code("a900 8d00e0 a904 8d00c0 8d01c0 8d01e0 a910 8d0020 a918 8d0120")
    code("a900 8510 58")
    mark("render")
    # Wait for a real rendering-driven external IRQ. No PPU address writes here.
    markers["render_poll"] = pc
    code("a510 f0fc 78 a900 8d0120")
    mark("end")
    code("4c00e1")
    pc = 0xE800
    mark("handler")
    code("48 a900 8d00e0 e610 68 40")
    pc = 0xE900
    code("40")
    prg[-6:] = struct.pack("<HHH", 0xE900, 0xE000, 0xE800)
    path = out / "mmc3.nes"
    path.write_bytes(b"NES\x1a" + bytes([2, 1, 0x40, 0]) + bytes(8) + prg + bytes(8192))
    (out / "markers").write_text("".join(f"{k} {v}\n" for k, v in markers.items()))
    return path


class PpuRead(NamedTuple):
    address: int
    bus_address: int
    scanline: int
    dot: int
    tick: int
    low_clock: int
    counter: int
    latch: int
    reload: int
    enabled: int


def render_edges(reads):
    assert reads and all(r.address == r.bus_address for r in reads)
    short_low = Counter()
    accepted = []
    for prev, now in zip(reads, reads[1:]):
        assert prev.tick <= now.tick
        if prev.address & 0x1000 or not (now.address & 0x1000):
            continue
        assert 0 < prev.low_clock <= prev.tick and now.low_clock == 0
        low_cycles = now.tick - prev.low_clock
        if low_cycles < 3:
            assert (now.counter, now.reload) == (prev.counter, prev.reload)
            short_low[low_cycles] += 1
        else:
            expected = (
                prev.latch if prev.reload or prev.counter == 0 else prev.counter - 1
            )
            assert now.counter == expected and not now.reload
            accepted.append(
                (now.scanline, now.dot, now.tick, low_cycles, prev.counter, now.counter)
            )
    assert short_low[1] and short_low[2]
    assert [e[-1] for e in accepted] == [4, 3, 2, 1, 0]
    return {
        "ppu_reads": len(reads),
        "short_low_cycles": dict(sorted(short_low.items())),
        "clocked_rises": accepted,
    }


def verify(out, trial):
    lines = (out / f"observations-{trial}").read_text().splitlines()
    opening, closing = [list(map(int, l.split()[1:])) for l in (lines[0], lines[-1])]
    samples = []
    for line in lines[1:-1]:
        name, *values = line.split()
        v = [int(x) if x not in ("true", "false") else x == "true" for x in values]
        samples.append((name, *v))
    by = {r[0]: r[1:] for r in samples}
    # tick, a12-low tick, reload value, counter, reload, enabled, PS, scanline, dot, PPU bus address.
    assert by["armed"][2:6] == (2, 0, True, True)
    for n, count in [(1, 2), (2, 1), (3, 0)]:
        lo, hi = by[f"low{n}"], by[f"high{n}"]
        assert lo[9] == 0 and 0 < lo[1] <= lo[0] and hi[9] == 0x1000 and hi[1] == 0
        assert hi[3:6] == (count, False, True) and hi[0] - lo[1] >= 3
    assert by["held"][3:6] == (2, False, True) and by["held"][9] == 0x1000
    assert by["acknowledged"][5] is False
    assert [by[f"disabled{i}"][3:6] for i in (1, 2, 3)] == [
        (2, False, False),
        (1, False, False),
        (0, False, False),
    ]
    assert all(by[k][2:6] == (0, 0, False, True) for k in ("zero", "reassert"))
    polls = [(r[1], r[4], r[8], r[9]) for r in samples if r[0] == "render_poll"]
    assert [x[1] for x in polls] == [4, 3, 2, 1, 0]
    rows = list(ROW.iter_unpack((out / f"rows-{trial}").read_bytes()))
    assert closing[0] - opening[0] == len(rows) and opening[3] == closing[3]
    assert all(
        r[0] == opening[0] + i
        and opening[1] <= r[1] <= closing[1]
        and opening[2] <= r[2] <= closing[2]
        and opening[4] <= r[3] <= closing[4]
        for i, r in enumerate(rows)
    )
    state = 0
    transitions = []
    admissions = []
    spans = []
    for r in rows:
        assert r[11] in (0, 1)
        if r[7] == 0 and r[11] != state:
            state = r[11]
            transitions.append((r[1], state, r[10] & 4))
        if r[7] == 1:
            assert r[11] & r[12] == 1 and r[13] & 8 and not (r[13] & 2)
            admissions.append(r)
    assert len(admissions) == 2
    assert [a[1] for a in transitions] == [1, 0] * 4
    assert [a[2] for a in transitions if a[1]] == [4, 4, 4, 0]
    assert by["low3"][0] < transitions[0][0] <= by["high3"][0] < admissions[0][1]
    assert by["disabled3"][0] < transitions[2][0] <= by["zero"][0]
    assert transitions[3][0] < transitions[4][0] <= by["reassert"][0]
    assert by["render"][0] < transitions[6][0] <= admissions[1][1]
    events = [r for r in rows if r[7]]
    for pos, a in enumerate(events):
        if a[7] != 1:
            continue
        phases = events[pos : pos + 13]
        assert [r[7] for r in phases] == [1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]
        _, hi, lo, choice, ps, vl, vh, entry, _, _, _, _, ret = phases
        assert (hi[8] << 8 | lo[8]) == a[4] == ret[4] and ps[8] & 0x30 == 0x20
        assert (
            choice[6] == vl[6] == 0xFFFE
            and vh[6] == 0xFFFF
            and (vh[8] << 8 | vl[8]) == entry[4] == 0xE800
        )
        spans.append(entry[1] - a[1])
    assert spans == [7, 7]
    normalized = [
        (r[0] - opening[0], r[1], r[2], r[3] - opening[4], *r[4:]) for r in rows
    ]
    reads = [
        PpuRead(*map(int, line.split()))
        for line in (out / f"render-reads-{trial}").read_text().splitlines()
    ]
    edges = render_edges(reads)
    # The high fetch which decrements 1→0 is followed by the independent CPU
    # end-cycle source sample and then actual hardware IRQ acceptance.
    assert edges["clocked_rises"][-1][2] <= transitions[-2][0] <= admissions[-1][1]
    report = dict(
        **edges,
        rows=len(rows),
        manual_counter=[by[k][3] for k in ("high1", "held", "high2", "high3")],
        disabled_counter=[by[f"disabled{i}"][3] for i in (1, 2, 3)],
        renderer_samples=polls,
        external_transitions=transitions,
        admissions=[r[1] for r in admissions],
        accept_to_vector_cpu_cycles=spans,
    )
    return opening[3], samples, normalized, report


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, default=default_binary())
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True)
    rom = cartridge(out)
    with (out / "log").open("w") as f:
        subprocess.run(
            [
                a.binary,
                "--testRunner",
                "--timeout=40",
                "--donotSaveSettings",
                "--debug.scriptWindow.allowIoOsAccess=true",
                Path(__file__).with_suffix(".lua"),
                rom,
            ],
            env=dict(
                os.environ,
                HOME=str(out),
                XDG_CONFIG_HOME=str(out),
                EMUCAP_MMC3_OUT=str(out),
            ),
            stdout=f,
            stderr=subprocess.STDOUT,
            timeout=60,
            check=True,
        )

    epoch0, pos0, rows0, summary = verify(out, 0)
    epoch1, pos1, rows1, _ = verify(out, 1)
    assert epoch1 > epoch0 and pos0 == pos1 and rows0 == rows1
    assert (out / "render-reads-0").read_bytes() == (
        out / "render-reads-1"
    ).read_bytes()
    print(
        json.dumps(
            dict(
                epochs=[epoch0, epoch1],
                rom_sha256=hashlib.sha256(rom.read_bytes()).hexdigest(),
                **summary,
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
