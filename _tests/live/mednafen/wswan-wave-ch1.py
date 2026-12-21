#!/usr/bin/env python3
"""Compare native channel 1 wave service, direct OUT owners and restored state."""
import argparse
import json
import runpy
import subprocess
import tempfile
from pathlib import Path

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

BASE = runpy.run_path(str(Path(__file__).with_name("wswan-cartridge-fetch.py")))
ROOT = BASE["ROOT"]
CPU = "wswan_cpu_instruction"
FENCE = "wswan_instruction_fence"


def generate(rom, steady):
    BASE["cartridge"](rom, "banks")
    image = bytearray(rom.read_bytes())
    code = bytearray.fromhex("fa 31c0 8ed8")
    ports = []

    def out(port, value):
        code.extend((0xB0, value))
        ports.append((0xF0000 + len(code), port, value))
        code.extend((0xE6, port))

    def delay():
        code.extend(bytes.fromhex("b91000 90 e2fd"))

    out(0x90, 0)
    for addr in range(0x100, 0x110):
        code.extend((0xC6, 6, addr & 255, addr >> 8, 0xC2))
    out(0x8F, 4)
    out(0x88, 0xA3)
    out(0x81, 0xFF)
    out(0x80, 0xFF)
    out(0x90, 1)
    delay()
    out(0x90, 0)
    out(0x80, 0xF0)
    delay()
    out(0x90, 1)
    delay()
    out(0x88, 2)
    delay()
    if steady:
        out(0x81, 5)
    else:
        out(0x90, 0)
    code.extend(bytes.fromhex("f4 ebfd"))
    image[0x20000 : 0x20000 + len(code)] = code
    image[-2:] = (sum(image[:-2]) & 65535).to_bytes(2, "little")
    rom.write_bytes(image)
    return ports


def validate(h):
    assert h["valid"] and h["capacity"] == 64 and h["format"] == "wswan_wave_ch1_v1"
    for kind in ("sample", "write"):
        assert [r["index"] for r in h[kind + "s"]] == list(
            range(max(0, h[kind + "_count"] - 64), h[kind + "_count"])
        )
    writes = {row["index"]: row for row in h["writes"]}
    for r in h["samples"]:
        owner = writes.get(r["volume_write"])
        if owner is not None:
            assert owner["port"] == 0x88 and owner["data"] == r["volume"]
            assert owner["next_sample"] <= r["index"] and owner["tick"] <= r["tick"]
        assert r["nibble"] == (r["ram_byte"] >> (4 * (r["position"] % 2))) & 15
        assert r["left"] == r["nibble"] * (r["volume"] >> 4)
        assert r["right"] == r["nibble"] * (r["volume"] & 15)
        assert 0 <= r["position"] < 32 and r["period"] < 2044
    assert all(x["tick"] <= y["tick"] for x, y in zip(h["samples"], h["samples"][1:]))


def run(a, rom, work, mode):
    ports = generate(rom, mode == "steady") if mode != "retail" else None
    w = BASE["Witness"](
        work,
        host_environment(
            a.binary,
            EMUCAP_PORT=str(BASE["free_port"]()),
            EMUCAP_EMU_HOME=str(work / "home"),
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

        def history():
            return w.call("get_state")["wswan_wave_ch1"]

        def step(n):
            w.call("step", dict(unit="frames", count=n))

        h0 = history()
        assert h0["write_count"] == h0["sample_count"] == 0
        if mode == "retail":
            for frame in range(8, 1201, 8):
                if a.press and frame >= 160:
                    buttons = {0: ["start"], 8: [], 32: ["a"], 40: []}.get(frame % 64)
                    if buttons is not None:
                        w.call(
                            "debug",
                            dict(
                                known_capability_revision=w.call("status")[
                                    "capability_revision"
                                ],
                                operation="set_input",
                                arguments=dict(buttons=buttons),
                            ),
                        )
                step(8)
                h = history()
                if any(s["left"] or s["right"] for s in h["samples"]):
                    break
            else:
                raise AssertionError(
                    "No nonzero retained channel 1 synthesis in 1200 fields"
                )
        else:
            frame = 1
            (work / "bundles").mkdir()
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin="reset_release",
                        frames=1,
                        output_root=str(work / "bundles"),
                        event_classes=["frame_boundary", CPU, FENCE, "frame_completed"],
                    ),
                ),
            )
            bundle = Path(ref["bundle_path"])
            verify_bundle_host(bundle, launch)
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
            rows = {
                r["payload"]["ordinal"]: r
                for r in BASE["events"](bundle)
                if r["class"] == CPU
            }
            h = history()
            assert [(r["pc"], r["port"], r["data"]) for r in h["writes"]] == ports
            for r in h["writes"]:
                dispatch = rows[r["owner_ordinal"]]
                assert (r["pc"], r["opcode"], r["owner_tick"]) == (
                    dispatch["payload"]["pc"],
                    0xE6,
                    dispatch["clock"]["tick"],
                )
                assert r["owner_tick"] <= r["tick"]
            writes = h["writes"]
            assert writes[3]["stored"] >> 8 == 7 and writes[4]["stored"] == 2047
            assert all(r["next_sample"] == 0 for r in writes[:9]), writes
            assert writes[9]["next_sample"] > 0
            assert h["sample_count"] > writes[9]["next_sample"]
            if mode == "generated":
                assert h["first_sample"] == 0
                for r in h["samples"]:
                    assert r["ram_byte"] == 0xC2 and r["ram_address"] == 0x100 + (
                        r["position"] >> 1
                    )
                    assert (r["volume_write"], r["volume"]) == (
                        (2, 0xA3) if r["index"] < writes[9]["next_sample"] else (9, 2)
                    )
                samples = h["samples"]
                assert all(
                    y["tick"] - x["tick"] == 16 for x, y in zip(samples, samples[1:])
                )
                step(1)
                assert history()["sample_count"] == h["sample_count"]
        validate(h)
        result = dict(
            mode=mode,
            frame=frame,
            content_sha256=file_digest(rom),
            host=launch["host_build"],
            retail_input="start+a" if mode == "retail" and a.press else "none",
            writes=h["write_count"],
            samples=h["sample_count"],
            first_retained_sample=h["first_sample"],
            sample_examples=h["samples"][:4],
            write_examples=h["writes"][-12:],
            server_sha256=file_digest(a.bin / "emucap-mcp"),
            volume_writers=[
                r
                for r in h["writes"]
                if r["index"] in {s["volume_write"] for s in h["samples"]}
            ],
        )
        if mode == "steady":
            save = work / "wave.state"
            w.call("save_state", dict(path=str(save)))
            w.call("load_state", dict(path=str(save)))
            restored = history()
            assert (
                restored["epoch"] != h["epoch"]
                and restored["write_count"] == restored["sample_count"] == 0
            )
            step(1)
            restored = history()
            validate(restored)
            assert restored["write_count"] == 0 and restored["sample_count"] > 64
            assert all(
                r["volume_write"] is None and r["ram_byte"] == 0xC2 and r["volume"] == 2
                for r in restored["samples"]
            )
            result["restored_samples"] = restored["sample_count"]
        return result
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--retail", type=Path)
    p.add_argument(
        "--press",
        action="store_true",
        help="Exercise Start and A in the retail guest after 152 fields",
    )
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    a.output.mkdir(exist_ok=True, parents=True)
    for mode in ["generated", "steady"] + (["retail"] if a.retail else []):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            result = run(
                a, a.retail if mode == "retail" else work / "wave.ws", work, mode
            )
            (a.output / (mode + ".json")).write_text(
                json.dumps(result, indent=2) + "\n"
            )
            print(mode, result["writes"], result["samples"], flush=True)
