"""Compare the host and replay reader on generated SNES save RAM layouts."""

import argparse
import json
import runpy
import struct
from pathlib import Path
from typing import NamedTuple

from recording_archive import digest
from support import ROOT

capture = runpy.run_path(str(Path(__file__).with_name("snes-ppu-lineage.py")))


class Layout(NamedTuple):
    name: str
    reset: int
    mode: int
    prg_shift: int
    save_shift: int
    store: int = 0
    load: int = 0
    physical: int = 0
    prefix: int = 0


# Explicit test vectors cover inside-page mirroring, a second snapshot
# slice, bank-range restarts, the extended reset banks and a copier prefix.
CASES = (
    Layout("small", 0, 0x20, 5, 1, 0x700900, 0xF00100, 0x100),
    Layout("large", 0, 0x20, 5, 8, 0x730100, 0xF30100, 0x30100),
    Layout("hirom", 0x8000, 0x21, 6, 5, 0x236100, 0xA76100, 0x6100),
    Layout("exlorom", 0x400000, 0x32, 13, 6, 0x710100, 0xF30100, 0x8100),
    Layout("exhirom", 0x408000, 0x35, 13, 7, 0x816100, 0xA16100, 0x2100, 512),
    Layout("absent", 0, 0x20, 5, 0),
)


def make(rom, case, *, power_on=False):
    if not case.save_shift:
        capture["fixture"](rom, power_on=power_on)
        return
    capture["fixture"](rom, palette_copy="sram-load", sram_ports=(case.store, case.load), power_on=power_on)
    data = bytearray(1024 << case.prg_shift)
    data[case.reset : case.reset + 32768] = rom.read_bytes()
    header = case.reset + 0x7FB0
    data[header + 0x25 : header + 0x29] = bytes([case.mode, 1, case.prg_shift, case.save_shift])
    # The existing checksum and its complement contribute 510 to the sum.
    checksum = sum(data) & 65535
    struct.pack_into("<HH", data, header + 0x2C, checksum ^ 65535, checksum)
    rom.write_bytes(bytes([0xA5]) * case.prefix + data)


def palette_uses(path, block):
    # Changing chip size can change untouched memory and which palette
    # entries the renderer uses. Check each board against its own rows.
    reads = 0
    with (path / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            event = json.loads(line)
            if event["frame"] != 2 or event["class"] != block:
                continue
            for row in capture["ROW"].iter_unpack(bytes.fromhex(event["payload"]["data"])):
                if row[6] == 11 and row[3] == 0:
                    assert row[5] == 0x1625
                    reads += row[4]
    return reads


def check(args, movie, case):
    rom = args.output / (case.name + (".smc" if case.prefix else ".sfc"))
    make(rom, case, power_on=args.block == capture["POWER_BLOCK"])
    path, manifest, record = capture["capture"](args, args.output / case.name, rom, 2, movie)
    pin = record["manifest_sha256"]
    q = (args.bin / "emucap", path, pin, rom, "--reader", "palette", "--frame", "2", "--address", "0")
    layout = ["--copier-header"] if case.prefix else []
    receipt = capture["lookup"](*q, *layout)
    assert receipt["event_block"] == args.block
    assert receipt["media_sha256"] == digest(rom)
    assert receipt["declared_copier_header_bytes"] == case.prefix
    interval = receipt["result"]["interval"]
    info = interval["sram_map"]
    size = 1024 << case.save_shift if case.save_shift else 0
    assert info["sram_header"] == case.reset + 0x7FB0 and info["sram_size"] == size
    snapshots = [s for s in receipt["terminal_snapshots"] if s["memory_type"] == "snesSaveRam"]
    assert sum(s["length"] for s in snapshots) == size
    assert sum(s["compared_bytes"] for s in snapshots) == (2 if size else 0)
    palette = receipt["result"]["readers"]["palette"]
    reads = palette["reads"]
    assert reads == palette_uses(path, args.block) > 0
    extra = {}
    if args.block == capture["POWER_BLOCK"]:
        fills = interval["power_on"]
        start = (size + 65536 + 128 + 131072) // 4
        assert fills["power_draw_start"] == start
        assert fills["power_draw_vram_end"] == start + 16384
        assert fills["power_draw_cgram_end"] == start + 16512
        full = capture["lookup"](args.bin / "emucap", path, pin, rom, *layout, "--require-power-on")
        assert full["result"]["selected_power_on_reads"] > 0
        extra = dict(power_on=fills, boot_reads=full["result"]["selected_power_on_reads"])
    if size:
        image = b"".join(
            (path / "snapshots" / (s["label"] + ".bin")).read_bytes()
            for s in sorted(manifest["request"]["terminal_snapshots"], key=lambda s: s["address"])
            if s["memory_type"] == "snesSaveRam"
        )
        assert len(image) == size and image[case.physical : case.physical + 2] == b"\x25\x96"
        assert reads == palette["rom_reads_via_sram_and_wram"] == palette["reads_with_sram"]
        assert interval["sram_source_reads"] == interval["sram_byte_writes"] == 2
        example = palette["examples"][0]
        assert example["word_value"] == 0x1625
        for i, lane in enumerate(("low", "high")):
            byte = example[lane]
            assert byte["prg_offset"] == case.reset + 0x420 + i
            assert byte["file_offset"] == byte["prg_offset"] + case.prefix
            store, load = [s for s in byte["steps"] if s["kind"] in ("sram_write", "sram")]
            assert store["kind"] == "sram_write" and load["kind"] == "sram"
            assert store["offset"] == load["offset"] == case.physical + i
            assert store["bus_address"] == case.store + i and load["bus_address"] == case.load + i
    else:
        assert not snapshots and interval["sram_source_reads"] == interval["sram_byte_writes"] == 0
        assert palette["reads_with_sram"] == 0
        capture["lookup"](*q, "--require-sram", fail="no selected word or Mode 7 byte")
    return {
        **extra,
        "manifest_sha256": pin,
        "reads": reads,
        "map": info,
        "snapshots": len(snapshots),
        "launch": manifest["runtime"]["launch_id"],
    }


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--power-on", action="store_true", help="also verify seeded PPU fills at each save size"
    )
    args = parser.parse_args()
    args.bin, args.output = args.bin.resolve(), args.output.resolve()
    args.output.mkdir(mode=0o700)
    args.block = capture["POWER_BLOCK"] if args.power_on else capture["SRAM_BLOCK"]
    movie = args.output / "input.movie"
    movie.write_bytes(b"0:\n1:\n")
    results = {}
    for case in CASES:
        results[case.name] = check(args, movie, case)
        print(case.name, json.dumps(results[case.name]), flush=True)
    assert len({v["launch"] for v in results.values()}) == len(CASES)
    capture["write_json"](args.output / "passed.json", results)


if __name__ == "__main__":
    main()
