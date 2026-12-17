"""Verify RUN standby, VBlank wake/RETI and the CPU-ordinal seams from reset."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

CPU = "ngp_cpu_instruction"
FENCE = "ngp_instruction_fence"
BASE = 0x200000
HANDLER = BASE + 0x300


def fixture(path, masked, timer):
    image = bytearray(65536)
    image[0x1C:0x20] = (BASE + 0x100).to_bytes(4, "little")
    image[0x23] = 0x10
    image[0x24:0x30] = b"EMUCAP IRQ  "
    code = bytearray()

    def store(address, value):
        code.extend(b"\xf2" + address.to_bytes(3, "little") + bytes([0, value]))

    # Four guest RAM bytes hold separate IRQ and resumed-foreground words.
    for i in range(4):
        store(0x4200 + i, 0)
    for i, b in enumerate(HANDLER.to_bytes(4, "little")):
        store((0x6FD4 if timer else 0x6FCC) + i, b)
    store(0x6E, 0)  # WDMOD.HALTM=RUN
    if timer:
        store(0x8000, 0)  # disable VBlank route
        store(0x73, 3)  # INTT0 priority
        store(0x22, 100)  # threshold: 100 T4 periods
        store(0x24, 2)  # timer 0 selects T4
        store(0x20, 1)  # timer 0 runs through CPU standby
    else:
        store(0x71, 3)  # INT4 priority
        store(0x8000, 0x80)  # VBlank INT4 enabled
    code.extend(bytes([6, 7 if masked else 0]))
    halt = BASE + 0x100 + len(code)
    code.extend(b"\x05\xd2\x02\x42\x00\x61\x68\xf8")  # HALT; INC.W 1,(4202); JR HALT
    image[0x100 : 0x100 + len(code)] = code
    image[0x300:0x306] = bytes.fromhex("d2 00 42 00 61 07")  # INC.W 1,(4200); RETI
    path.write_bytes(image)
    return halt


def campaign(a, name, total, span, masked=False, timer=False):
    out = a.output / name
    out.mkdir()
    rom = out / "standby.ngc"
    halt = fixture(rom, masked, timer)
    env = host_environment(
        a.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_REPO_ROOT=str(a.repo),
    )
    w = Witness(out, env, a.bin / "emucap-mcp")
    launch = None
    services = 0
    parked_once = False
    pos = 0
    ticks = []
    restored = []
    first_epoch = None
    trace_rows = 0
    index = out / "index.jsonl"
    try:
        w.process.initialize()
        launch = w.launch_frozen("ngp", rom)
        verify_launch(launch, a.binary)
        rev = w.call("status")["capability_revision"]

        def record(start, n, origin):
            result = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=rev,
                    arguments=dict(
                        frames=n,
                        origin=origin,
                        event_classes=["frame_boundary", CPU, FENCE, "frame_completed"],
                        output_root=str(out),
                    ),
                ),
            )
            assert result["integrity"] == "complete" and result["dropped"] == 0, result
            bundle = Path(result["bundle_path"])
            verify_bundle_host(bundle, launch)
            return {k: result[k] for k in ("bundle_path", "manifest_sha256")}

        def items(ref):
            bundle = Path(ref["bundle_path"])
            for member in sorted((bundle / "events").glob("*.ndjson")):
                with member.open() as stream:
                    yield from map(json.loads, stream)

        with index.open("w") as handle:
            print(
                json.dumps(dict(origin="reset_release", f_start=0, f_end=total)),
                file=handle,
            )
            for start in range(0, total, span):
                ref = record(
                    start,
                    min(total - start, span),
                    "reset_release" if start == 0 else "next_frame_boundary",
                )
                print(json.dumps(ref), file=handle)
                for e in items(ref):
                    p = e["payload"]
                    if e["class"] == FENCE:
                        if first_epoch is None:
                            assert p["ordinal"] == e["clock"]["tick"] == 0
                            first_epoch = p["epoch"]
                        assert first_epoch == p["epoch"]
                        continue
                    if e["class"] != CPU:
                        continue
                    pc = p["pc"]
                    if not trace_rows:
                        assert pc == BASE + 0x100 and p["ordinal"] == 0
                    if pc == halt:
                        assert p["opcode"] == 5
                        base_sp = p["xsp"]
                        base_sr = p["sr"]
                    if parked_once:
                        assert not masked
                        expected = [HANDLER, HANDLER + 5, halt + 1, halt + 6, halt]
                        assert pc == expected[pos], (e["frame"], pc, expected[pos])
                        if pos < 2:
                            assert (
                                p["xsp"] == base_sp - 6 and ((p["sr"] >> 12) & 7) == 4
                            )
                        elif pos == 2:
                            assert p["xsp"] == base_sp and p["sr"] == base_sr
                        if pos == 0:
                            ticks.append(e["clock"]["tick"])
                            services += 1
                        if pos == 1:
                            assert p["opcode"] == 7
                        pos = (pos + 1) % 5
                    if pc == halt:
                        parked_once = True
                    trace_rows += 1
        ram = bytes.fromhex(
            w.call("read_memory", dict(memory_type="ram", address=0x200, length=4))[
                "hex"
            ]
        )
        if timer:
            assert services > 1 and all(
                b - a == 102400 for a, b in zip(ticks, ticks[1:])
            ), ticks
        expected = services if timer else (0 if masked else total - 1)
        assert (
            services == expected and ram == (expected & 65535).to_bytes(2, "little") * 2
        ), (services, ram)
        if masked:
            saved = out / "halted.state"
            w.call("save_state", dict(path=str(saved)))
            w.call("load_state", dict(path=str(saved)))
            ref = record(total, 2, "next_frame_boundary")
            seen = list(items(ref))
            assert all(e["class"] != CPU for e in seen)
            fences = [e for e in seen if e["class"] == FENCE]
            assert len(fences) == 2 and fences[0]["payload"]["epoch"] != first_epoch
            assert (
                fences[0]["payload"]["ordinal"] == fences[1]["payload"]["ordinal"] == 0
            )
            assert fences[0]["clock"]["tick"] < fences[1]["clock"]["tick"]
            subprocess.run(
                [
                    a.bin / "emucap",
                    "verify-instruction-trace",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ],
                capture_output=True,
                check=True,
            )
            reset_ref = record(0, 1, "reset_release")
            reset_rows = list(items(reset_ref))
            first = next(e for e in reset_rows if e["class"] == CPU)
            assert first["payload"]["ordinal"] == first["clock"]["tick"] == 0
            assert (
                first["payload"]["pc"] == BASE + 0x100
                and first["payload"]["epoch"] != fences[0]["payload"]["epoch"]
            )
            assert [e["payload"]["pc"] for e in reset_rows if e["class"] == CPU][
                -1
            ] == halt
        if timer:
            # Both branches start in RUN standby with the next timer IRQ pending in the future.
            saved = out / "timer-standby.state"
            w.call("save_state", dict(path=str(saved)))
            for _ in range(2):
                w.call("load_state", dict(path=str(saved)))
                ref = record(total, 2, "next_frame_boundary")
                archive = list(items(ref))
                ops = [e for e in archive if e["class"] == CPU]
                fences = [e for e in archive if e["class"] == FENCE]
                assert len(ops) == 10 and ops[0]["payload"]["pc"] == HANDLER
                assert ops[0]["clock"]["tick"] > fences[0]["clock"]["tick"]
                assert [e["payload"]["pc"] for e in ops] == [
                    HANDLER,
                    HANDLER + 5,
                    halt + 1,
                    halt + 6,
                    halt,
                ] * 2
                assert (
                    ops[0]["payload"]["xsp"] == base_sp - 6
                    and ops[2]["payload"]["xsp"] == base_sp
                )
                after = bytes.fromhex(
                    w.call(
                        "read_memory", dict(memory_type="ram", address=0x200, length=4)
                    )["hex"]
                )
                assert after == (services + 2).to_bytes(2, "little") * 2
                checked = json.loads(
                    subprocess.check_output(
                        [
                            a.bin / "emucap",
                            "verify-instruction-trace",
                            ref["bundle_path"],
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                assert checked["instruction_records"] == len(ops)
                epoch = fences[0]["payload"]["epoch"]
                for e in ops:
                    del e["payload"]["epoch"]
                    e["frame"] -= fences[0]["frame"]
                restored.append(
                    dict(
                        epoch=epoch,
                        wake_tick=ops[0]["clock"]["tick"],
                        ram=after.hex(),
                        sha256=hashlib.sha256(
                            json.dumps(ops, sort_keys=True).encode()
                        ).hexdigest(),
                    )
                )
            assert (
                restored[0]["epoch"] != restored[1]["epoch"]
                and restored[0]["sha256"] == restored[1]["sha256"]
            )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()
    receipt = json.loads(
        subprocess.check_output(
            [a.bin / "emucap", "verify-instruction-campaign", index]
        )
    )
    assert receipt["instruction_records"] == trace_rows
    return index, dict(
        rom=hashlib.sha256(rom.read_bytes()).hexdigest(),
        interval=receipt,
        services=services,
        ram=ram.hex(),
        first_tick=ticks[0] if ticks else None,
        last_tick=ticks[-1] if ticks else None,
        tick_deltas=sorted(set(b - a for a, b in zip(ticks, ticks[1:]))),
        halt_pc=halt,
        restored=restored,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument("--window", type=int, default=120)
    parser.add_argument("--keep", action="store_true")
    a = parser.parse_args()
    if a.frames < 4 * a.window or a.frames % (2 * a.window) or a.window < 1:
        parser.error("choose at least four complete paired windows")
    a.output.mkdir()
    split, short = campaign(a, "split", a.frames, a.window)
    whole, long = campaign(a, "whole", a.frames, 2 * a.window)
    _, masked = campaign(a, "masked", 4, 2, True)
    _, timer = campaign(a, "timer", 4, 2, timer=True)
    merged = json.loads(
        subprocess.check_output(
            [a.bin / "emucap", "compare-instruction-campaigns", split, whole]
        )
    )
    assert all(short[k] == long[k] for k in short if k != "interval")
    lines = split.read_text().splitlines()
    wrong = split.with_name("omitted.jsonl")
    wrong.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    rejected = subprocess.run(
        [a.bin / "emucap", "verify-instruction-campaign", wrong],
        capture_output=True,
        text=True,
    )
    assert rejected.returncode and "seam" in rejected.stderr
    (a.output / "proof.json").write_text(
        json.dumps(
            dict(
                split=short,
                whole=long,
                masked=masked,
                timer=timer,
                compare=merged,
                removed=rejected.stderr.strip(),
            ),
            indent=2,
        )
        + "\n"
    )
    if not a.keep:
        for name in ("split", "whole", "masked", "timer"):
            shutil.rmtree(a.output / name)


if __name__ == "__main__":
    main()
