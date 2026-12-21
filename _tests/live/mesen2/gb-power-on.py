#!/usr/bin/env python3
"""Compare standalone GB and GBC power-on state in independent managed processes."""

import argparse
import importlib
import json
import shutil
from contextlib import contextmanager
from pathlib import Path

import gb_mapper_fixture as mappers

managed = importlib.import_module("managed-headless")
MAPPERS = ("rom", "sgb-flag", "mbc1", "mbc1m", "mbc2", "mbc3", "mbc3-rtc", "mbc5")


def cartridge(system, header, mapper, path):
    if mapper in mappers.BANK_CASES:
        mappers.build(header, path, mapper)
        return
    program = None
    if mapper == "mbc3-rtc":
        # Enable RAM, select RTC seconds, latch and copy to $C010 in a tight loop.
        setup = bytes.fromhex("f3 3e0a ea0000 3e08 ea0040")
        sample = bytes.fromhex("af ea0060 3c ea0060 fa00a0 ea10c0")
        program = setup + sample + bytes([0x18, (-len(sample) - 2) & 255])
    elif mapper == "mbc5-sram":
        # Enable external RAM and write a marker before the next power cycle.
        program = bytes.fromhex("f3 3e0a ea0000 3e5a ea00a0 18fe")
    managed.polls.cartridge(system, path, header, program)
    if mapper == "rom":
        return
    rom = bytearray(path.read_bytes())
    if mapper == "mbc3-rtc":
        rom[0x147:0x14A] = bytes([0x10, 0, 2])  # timer, RAM and battery
    elif mapper == "mbc5-sram":
        rom[0x147:0x14A] = bytes([0x1B, 0, 2])  # RAM and battery, no timer
    else:
        assert mapper == "sgb-flag"
        rom[0x146], rom[0x14B] = 3, 0x33
    rom[0x14D] = (-sum(rom[0x134:0x14D]) - 25) & 255
    rom[0x14E:0x150] = bytes(2)
    rom[0x14E:0x150] = (sum(rom) & 65535).to_bytes(2, "big")
    path.write_bytes(rom)


def read(call, region, address, length):
    data = call("read_memory", {"memory_type": region, "address": address, "length": length})
    return bytes.fromhex(data["hex"])


def initial_ram(call, status, system, mapper):
    regions = {r["memory_type"]: r["size"] for r in status["memory_regions"]}
    sizes = {"gbHighRam": 127, "gbSpriteRam": 160}
    sizes["gbWorkRam"], sizes["gbVideoRam"] = (32768, 16384) if system == "gbc" else (8192, 8192)
    if mapper in ("mbc2", "mbc3-rtc", "mbc5-sram"):
        sizes["gbCartRam"] = 512 if mapper == "mbc2" else 8192
    for name, size in sizes.items():
        assert regions[name] == size
        value = 0xF0 if name == "gbCartRam" and mapper == "mbc2" else 0
        for offset in range(0, size, 4096):
            length = min(size - offset, 4096)
            assert read(call, name, offset, length) == bytes([value]) * length, (name, offset)
    return sizes


def require_refusal(call, status, folder, origin):
    assert not status["recording_capability"].get("repeatability")
    try:
        managed.debug(
            call,
            status,
            "record_window",
            origin=origin,
            frames=1,
            output_root=str(folder),
            require_repeatable=True,
        )
    except RuntimeError as error:
        if "does not advertise repeatable recording" not in str(error):
            raise
    else:
        raise AssertionError(f"{origin} should reject require_repeatable")


def check_reload(call, status, folder):
    current = call("status", {})
    assert managed.debug(call, current, "power_cycle")["reconnected"]
    reloaded = call("status", {})
    assert reloaded["runtime_instance"]["launch_id"] == status["runtime_instance"]["launch_id"]
    require_refusal(call, reloaded, folder, "next_frame_boundary")


@contextmanager
def session(args, folder, rom, system, **options):
    # The managed helper creates this private folder exclusively and verifies
    # process exit on success. Keep failed homes for diagnosis.
    with managed.session(args, folder, rom, system, False, **options) as live:
        yield live
    if not args.keep_homes:
        shutil.rmtree(folder / "home")


def sample(args, folder, rom, system, mapper):
    # Request start_frozen=false so the profile itself has to stop before the first opcode.
    with session(args, folder, rom, system, frozen=False, repeatable=True) as (call, status):
        start = status["launch_start"]
        assert status["state"] == "frozen" and start["boundary"] == "pre_first_instruction"
        identity = status["runtime_instance"]["execution_profile"]
        assert identity["id"] == "mesen_gb_repeatable"
        assert (
            identity["conditions_sha256"]
            == start["conditions_sha256"]
            == managed.digest(managed.ROOT / "adapters/mesen2/gb-repeatable-profile.json")
        )
        cpu = status["processor_observation"]
        assert (cpu["instruction_ordinal"], cpu["pc"], cpu["clock"]["value"]) == (1, 0, 10)
        result = {
            "build": status["server_build"],
            "components": status["host_build"]["runtime_components_sha256"],
            "identity": identity,
            "checked_bytes": initial_ram(call, status, system, mapper),
        }
        assert call("status", {})["processor_observation"] == cpu
        state = folder / "first.mss"
        assert call("save_state", {"path": str(state)})["bytes"] == state.stat().st_size > 0
        result["power_on"] = managed.digest(state)
        if mapper == "mbc3-rtc":
            samples = []
            for count in (90, 65):
                assert call("step", {"unit": "frames", "count": count})["count"] == count
                # A frame callback can park within an instruction. Sample at a CPU halt.
                assert call("step", {"unit": "instructions", "count": 1})["count"] == 1
                tick = call("status", {})["processor_observation"]["clock"]["value"]
                seconds = read(call, "gbWorkRam", 0x10, 1)[0]
                assert seconds == tick // 4194304, (tick, seconds)
                samples.append([tick, seconds])
            assert samples[1][1] > samples[0][1] > 0
            result["rtc"] = samples
            if args.controls:
                check_reload(call, status, folder)
                assert [p.stat().st_size for p in folder.rglob("*.rtc")] == [13]
        return status["runtime_instance"]["launch_id"], result


def controls(args, folder, header, system):
    name = folder / f"sensor.{system}"
    cartridge(system, header, "mbc7", name)
    try:
        with managed.session(args, folder / "sensor", name, system, False):
            raise AssertionError("MBC7 should not advertise repeatability")
    except RuntimeError as error:
        if "controlled launch host lacks repeatable_recording" not in str(error):
            raise
    name = folder / f"battery.{system}"
    cartridge(system, header, "mbc5-sram", name)
    battery = folder / "battery"
    with session(args, battery, name, system, frozen=False, repeatable=True) as (call, status):
        initial_ram(call, status, system, "mbc5-sram")
        assert call("step", {"unit": "frames", "count": 90})["count"] == 90
        assert call("step", {"unit": "instructions", "count": 1})["count"] == 1
        assert read(call, "gbCartRam", 0, 1) == b"\x5a"
        check_reload(call, status, battery)
        assert not list(battery.rglob("*.rtc"))
        assert [p.read_bytes() for p in battery.rglob("*.srm")] == [b"\x5a" + bytes(8191)]
    name = folder / f"ordinary.{system}"
    cartridge(system, header, "rom", name)
    ordinary = folder / "ordinary"
    with session(args, ordinary, name, system, repeatable=False) as (call, status):
        assert not status["runtime_instance"]["execution_profile"]
        assert any(read(call, "gbWorkRam", 0, 4096))
        require_refusal(call, status, ordinary, "launch_first_instruction")
        assert call("status", {})["processor_observation"] == status["processor_observation"]


def main():
    if not __debug__:
        raise SystemExit("Enable Python assertions to run the witness")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--header", type=Path, required=True, help="source of the 48-byte boot logo")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=managed.ROOT / "target/release")
    parser.add_argument("--expected-build")
    parser.add_argument("--systems", nargs="+", choices=["gb", "gbc"], default=["gb", "gbc"])
    parser.add_argument("--mappers", nargs="+", choices=MAPPERS, default=MAPPERS)
    parser.add_argument("--controls", action="store_true")
    parser.add_argument(
        "--keep-homes", action="store_true", help="retain portable copies after verified stops"
    )
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True)
    for system in args.systems:
        folder = root / system
        folder.mkdir(mode=0o700)
        for mapper in args.mappers:
            rom = folder / f"{mapper}.{system}"
            cartridge(system, args.header, mapper, rom)
            runs = [sample(args, folder / f"{mapper}-{n}", rom, system, mapper) for n in range(2)]
            assert runs[0][0] != runs[1][0] and runs[0][1] == runs[1][1], runs
            summary = {"rom": managed.digest(rom), "launches": [row[0] for row in runs], **runs[0][1]}
            (folder / f"{mapper}.json").write_text(json.dumps(summary, indent=2) + "\n")
            print(system, mapper, summary["power_on"], summary.get("rtc", []), flush=True)
        if args.controls:
            controls(args, folder, args.header, system)
            print(system, "MBC7, saved SRAM and ordinary launch controls passed", flush=True)


if __name__ == "__main__":
    main()
