#!/usr/bin/env python3
"""Exercise timer-paced SoundDMA directly from V30MZ guest code and restore it mid-loop."""
import argparse
import copy
import hashlib
import json
import runpy
import tempfile
from pathlib import Path
from wswan_sound_dma import verify
from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

BASE = runpy.run_path(str(Path(__file__).with_name("wswan-cartridge-fetch.py")))
ROOT = BASE["ROOT"]


def cartridge(path, repeat):
    BASE["cartridge"](path, "banks")
    rom = bytearray(path.read_bytes())
    code = bytearray.fromhex("fa 31c0 8ed8")

    def out(port, value):
        code.extend((0xB0, value, 0xE6, port))

    def transfer(source, length, control):
        for p, v in [
            (0x4A, source),
            (0x4B, source >> 8),
            (0x4C, source >> 16),
            (0x4E, length),
            (0x4F, length >> 8),
            (0x50, length >> 16),
            (0x52, control),
        ]:
            out(p, v & 255)

    def wait():
        code.extend(bytes.fromhex("e452 a880 75fa"))

    def read(port, addr):
        code.extend((0xE4, port, 0xA2, addr & 255, addr >> 8))

    out(0x16, 255)
    for i, b in enumerate([0x42, 0x82, 0xE4]):
        code.extend((0xC6, 6, i, 3, b))
    out(0x94, 9)  # Voice left half, right full when DAC is enabled.
    if repeat:
        out(0x90, 0x22)
        transfer(0x300, 3, 0x8B)
    else:
        out(0x90, 0)
        transfer(0x300, 3, 0x83)
        wait()
        read(0x89, 0x400)
        out(0x90, 0x22)
        transfer(0x300, 3, 0x83)
        wait()
        read(0x4A, 0x401)
        out(0x6A, 0x88)
        out(0x6B, 0x40)
        transfer(0x302, 3, 0xF0)  # Bit 5 is masked by the device.
        wait()
        read(0x4A, 0x402)
        out(0x6A, 0)
        transfer(0x300, 1, 0x91)
        wait()
        read(0x52, 0x403)
    code.extend(bytes.fromhex("f4 ebfd"))
    rom[0x20000 : 0x20000 + len(code)] = code
    rom[-2:] = (sum(rom[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(rom)


def run(a, tmp, repeat):
    rom = tmp / "test.ws"
    cartridge(rom, repeat)
    w = BASE["Witness"](
        tmp,
        host_environment(
            a.binary,
            EMUCAP_PORT=str(BASE["free_port"]()),
            EMUCAP_EMU_HOME=str(tmp / "home"),
            EMUCAP_REPO_ROOT=str(ROOT),
        ),
        a.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="wswan",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, a.binary)
        get = lambda: w.call("get_state")
        frozen = get()
        bdir = tmp / "bundles"
        bdir.mkdir()
        ref = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=dict(
                    origin="next_frame_boundary",
                    frames=1,
                    event_classes=[
                        "frame_boundary",
                        "wswan_cpu_instruction",
                        "wswan_instruction_fence",
                        "frame_completed",
                    ],
                    output_root=str(bdir),
                ),
            ),
        )
        bundle = Path(ref["bundle_path"])
        verify_bundle_host(bundle, launch)
        import subprocess

        subprocess.run(
            [
                a.bin / "emucap",
                "verify-instruction-trace",
                bundle,
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            stdout=subprocess.DEVNULL,
            check=True,
        )
        fences = [
            (r["payload"]["ordinal"], r["clock"]["tick"])
            for r in BASE["events"](bundle)
            if r["class"] == "wswan_instruction_fence"
        ]
        first = get()

        def coord(s):
            c = s["processor_observation"]["clock"]
            return c["next_dispatch_ordinal"], c["value"]

        assert fences == [coord(frozen), coord(first)], fences
        rows = verify(frozen, first)
        summary = dict(
            host=launch["host_build"],
            server_sha256=file_digest(a.bin / "emucap-mcp"),
            rom_sha256=file_digest(rom),
            manifest_sha256=ref["manifest_sha256"],
            first_field=len(rows),
            examples=rows[:10],
        )
        if not repeat:
            assert [r["value"] for r in rows] == [0x42, 0x82, 0xE4] * 2 + [
                0xE4,
                0x82,
                0x42,
                0x42,
            ]
            assert [r["serviced"] for r in rows] == [0] * 3 + [1] * 6 + [0]
            for r in rows[3:6]:
                assert (r["left"], r["right"]) == (r["value"] >> 1, r["value"])
            for r in rows[6:9]:
                signed = int.from_bytes(bytes([r["value"]]), "little", signed=True)
                assert (r["left"], r["right"]) == (signed * 8, 0)
            assert rows[6]["control"] == 0xD0 and all(
                r["timer"] == 5 for r in rows[6:9]
            )
            summary["slow_timer_ticks"] = [r["tick"] for r in rows[6:9]]
            assert all(y["tick"] > x["tick"] for x, y in zip(rows[6:8], rows[7:9]))
            w.call("step", dict(unit="frames", count=1))
            assert verify(first, get()) == []
            raw = w.call(
                "read_memory", dict(memory_type="physical", address=0x400, length=4)
            )
            assert raw["hex"].lower() == "e403ff11", raw
            summary["guest_ram"] = raw["hex"]
            forged = copy.deepcopy(first)
            row = bytearray.fromhex(forged["wswan_sound_dma"]["rows_le"])
            row[53] ^= 1
            forged["wswan_sound_dma"]["rows_le"] = row.hex()
            try:
                verify(frozen, forged)
            except ValueError as e:
                summary["forgery"] = str(e)
            else:
                raise AssertionError("forged consumed DMA accepted")
        else:
            for r in rows:
                assert r["source"] == 0x300 + r["index"] % 3 and r["serviced"] == 1
            save = tmp / "dma.state"
            w.call("save_state", dict(path=str(save)))
            w.call("step", dict(unit="frames", count=1))
            second = get()
            r1 = verify(first, second)
            w.call("step", dict(unit="frames", count=1))
            third = get()
            r2 = verify(second, third)
            assert len(r1) == len(r2) == 512
            try:
                verify(first, third)
            except ValueError as e:
                summary["overwrite"] = str(e)
            else:
                raise AssertionError("overwritten 1024 accepted")
            w.call("load_state", dict(path=str(save)))
            restored = get()
            try:
                verify(first, restored)
            except ValueError as e:
                summary["old_epoch"] = str(e)
            else:
                raise AssertionError("mixed epoch accepted")
            w.call("step", dict(unit="frames", count=1))
            replay = verify(restored, get())

            def normalized(r):
                return {
                    k: v for k, v in r.items() if k not in ("index", "tick", "next_cpu")
                }

            assert [normalized(r) for r in r1] == [normalized(r) for r in replay]
            assert [r["tick"] - r1[0]["tick"] for r in r1] == [
                r["tick"] - replay[0]["tick"] for r in replay
            ]
            summary.update(
                two_fields=len(r1) + len(r2),
                restored=len(replay),
                chain=third["wswan_sound_dma"]["sha256_chain"],
            )
        return summary
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.output.mkdir(exist_ok=True, parents=True)
    for mode in ("finite", "repeat"):
        with tempfile.TemporaryDirectory() as tmp:
            result = run(a, Path(tmp), mode == "repeat")
        (a.output / (mode + ".json")).write_text(json.dumps(result, indent=2) + "\n")
        print(mode, result["first_field"], flush=True)
