#!/usr/bin/env python3
"""Resolve actual TLCS-900H first bytes across both cart windows, guest flash writes, RAM and retail."""
import argparse
import json
import subprocess
import sys
from pathlib import Path
from host_identity import host_environment, verify_launch, verify_bundle_host
from dispatch_window import dispatch_window

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port


def fixture(path, status_probe=False):
    image = bytearray(0x210000)
    entry = 0x200100
    image[0x1c:0x20] = entry.to_bytes(4, "little")
    image[0x23] = 0x10
    image[0x24:0x30] = b"EMUCAP FLASH"

    def call(addr):
        return b"\x1d" + addr.to_bytes(3, "little")

    def store(addr, byte):
        return b"\xf2" + addr.to_bytes(3, "little") + bytes([0, byte])

    low, high, ram = 0x200300, 0x800300, 0x4100
    for offset in (0x300, 0x200300, 0x20000, 0x30000):
        image[offset:offset + 2] = bytes([0, 0x0e])  # NOP, RET
    program = (call(low) + call(high) + store(0x202aaa, 0xaa) + store(low, 0x10)
               + call(low) + store(0x205555, 0x55) + store(low, 0) + call(low)
               + store(ram, 0) + store(ram + 1, 0x0e) + call(ram)
               + call(0x220000) + call(0x230000) + bytes.fromhex("68fe"))
    if status_probe:
        # A later cartridge access clears FlashStatusEnable. Execute the arming
        # write and the complete following jump out of RAM to reach the status byte.
        ram_program = store(0x220000, 0) + bytes.fromhex("1b 00 00 22")
        program = b"".join(store(ram + i, value) for i, value in enumerate(ram_program))
        program += bytes.fromhex("1b 00 41 00")
    image[0x100:0x100 + len(program)] = program
    path.write_bytes(image)


def run(args, media, name):
    out = args.output / name
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(args.binary, EMUCAP_REPO_ROOT=str(args.repo), EMUCAP_EMU_HOME=str(out / "home"),
                           EMUCAP_PORT=str(free_port()))
    witness = Witness(out, env, args.server)
    launch = None
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.call("launch", dict(system="ngp", content_path=str(media),
                                             start_frozen=True, sound=False, display=False))
        verify_launch(launch, args.binary)
        status = witness.call("status")
        trace, fences, _, rows = dispatch_window(witness.call, args.cli, bundles, status,
                                                  "reset_release", "ngp", 1)
        bundle = bundles / trace["capture_id"]
        verify_bundle_host(bundle, launch)
        assert fences[0]["payload"]["ordinal"] == fences[0]["clock"]["tick"] == 0
        entry = int.from_bytes(media.read_bytes()[0x1c:0x20], "little") & 0xffffff
        assert rows[0]["payload"]["pc"] == entry
        addresses = [entry]
        if name == "generated":
            addresses += [0x200300, 0x800300, 0x4100, 0x220000, 0x230000, 0x9fffff]

        if name == "status":
            addresses.append(0x220000)
        if name == "retail":
            with (bundle / "events/segment-000.ndjson").open() as stream:
                bios = next((e["payload"]["pc"] for line in stream if (e := json.loads(line))["class"] ==
                             "ngp_cpu_instruction" and e["payload"]["pc"] >= 0xff0000), None)
            if bios is not None:
                addresses.append(bios)

        def command(addr, rom):
            return [args.cli, "lookup-ngp-cartridge-fetch", bundle, "--manifest-sha256",
                    trace["manifest_sha256"], "--rom", rom, "--address", hex(addr)]

        results = {hex(a): json.loads(subprocess.check_output(command(a, media))) for a in addresses}
        first = results[hex(entry)]["locations"][0]
        assert first["source"] == "cartridge_matching" and first["first_ordinal"] == 0
        if name == "status":
            hits = results["0x220000"]["locations"]
            assert any(h["source"] == "flash_status_or_cartridge" and h["opcode"] == 0xff
                       and h["cartridge_offset"] is None for h in hits), hits
        if name == "retail" and bios is not None:
            assert results[hex(bios)]["locations"][0]["source"] == "hle_bios"
        if name == "generated":
            low = results["0x200300"]["locations"]
            assert {(h["source"], h["cartridge_offset"], h["raw_byte"], h["opcode"], h["count"])
                    for h in low} == {("cartridge_matching", 0x300, 0, 0, 2),
                                      ("cartridge_changed", 0x300, 0, 0x10, 1)}, low
            high = results["0x800300"]["locations"][0]
            assert high["cartridge_offset"] == 0x200300 and high["opcode"] == 0
            assert results["0x4100"]["locations"][0]["source"] == "work_ram"
            for a in ("0x220000", "0x230000"):
                assert results[a]["locations"][0]["source"] == "flash_status_or_cartridge"
                assert results[a]["locations"][0]["cartridge_offset"] is None
            assert not results["0x9fffff"]["locations"]
            wrong = out / "wrong.ngc"
            data = bytearray(media.read_bytes())
            data[-1] ^= 1
            wrong.write_bytes(data)
            failed = subprocess.run(command(entry, wrong), capture_output=True, text=True)
            assert failed.returncode and "differs from managed media" in failed.stderr
        (out / "summary.json").write_text(json.dumps(dict(host=launch["host_build"], trace=trace,
             results=results), indent=2) + "\n")
    finally:
        try:
            if launch is not None:
                witness.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            witness.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--retail", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    cart = args.output / "generated.ngc"
    fixture(cart)
    run(args, cart, "generated")
    status_cart = args.output / "status.ngc"
    fixture(status_cart, status_probe=True)
    run(args, status_cart, "status")
    if args.retail:
        run(args, args.retail.resolve(), "retail")
