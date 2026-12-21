"""Exercise ARM/Thumb EWRAM execution, real DMA3 and prefetch overwrite through managed debug."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from saved_recording_checks import stage_save
from support import default_binary, staged_core

BASE = 0x08000000
WORD = 0x02000100
MIRROR = 0x02040100
RET = 0xE12FFF1E


def fixture(out, *, archive=False):
    bios, rom, _ = importlib.import_module("gba-irq-boundaries").firmware_and_rom(
        out, False
    )
    source = Path(__file__).with_suffix(".S")
    subprocess.run(
        [
            "clang",
            "-target",
            "armv4t-none-eabi",
            *(["-DARCHIVE"] if archive else []),
            "-c",
            source,
            "-o",
            out / "guest.o",
        ],
        check=True,
    )
    subprocess.run(
        [
            "ld.lld.exe" if os.name == "nt" else "ld.lld",
            "-Ttext=0x08000000",
            "--oformat=binary",
            out / "guest.o",
            "-o",
            out / "guest.bin",
        ],
        check=True,
    )
    rom.write_bytes((out / "guest.bin").read_bytes().ljust(32768, b"\0"))
    return bios, rom


def check_origin(receipt):
    rows = receipt["executions"]
    assert receipt["omitted"] == 0 and len(rows) == 7 and receipt["dma_writes"] == 1, (
        receipt
    )
    check_initial_calls(rows)


def check_initial_calls(rows):
    assert [(r["address"], r["opcode"]) for r in rows] == [
        (WORD, RET),
        (MIRROR, RET),
        (WORD, RET),
        (WORD, 0xE3A00007),
        (WORD, 0x202A),
        (WORD + 2, 0x4770),
        (WORD, RET),
    ], rows

    def owners(row):
        return [b["writer"] for b in row["service"]["bytes"]]

    first, second, stale, fresh, thumb, thumb_ret, dma = rows
    a, b = owners(first)[0], owners(second)[0]
    assert a["index"] < b["index"] and a["value"] == b["value"] == RET
    assert (a["address"], b["address"]) == (WORD, MIRROR)
    assert (
        a["dispatch"]["pc"] != b["dispatch"]["pc"]
        and a["dispatch"]["ordinal"] < b["dispatch"]["ordinal"]
    )
    assert all(x == b for x in owners(stale))
    replacement = owners(fresh)[0]
    assert stale["service"]["index"] < replacement["index"] < fresh["service"]["index"]
    assert stale["service"]["tick"] <= replacement["tick"] <= stale["tick"]
    assert replacement["dispatch"]["pc"] == WORD - 4
    assert all(x["dispatch"]["width"] == 2 and x["width"] == 4 for x in owners(thumb))
    assert all(
        x["dispatch"]["width"] == 2 and x["width"] == 2 and x["address"] == MIRROR + 2
        for x in owners(thumb_ret)
    )
    assert all(
        x["actor"] == "dma"
        and x["channel"] == 3
        and x["source"] == BASE + 0x380
        and x["source_kind"] == "memory_read"
        and x["source_tick"] <= x["tick"]
        for x in owners(dma)
    )


def run(args, out):
    bios, rom = fixture(out)
    save = out / "origin" / "settled.mst"
    result = {}
    for restoring in (False, True):
        case = out / ("restore" if restoring else "origin")
        case.mkdir()
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(args.repo),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(case / "home"),
            EMUCAP_GBA_BIOS=str(bios),
        )
        env.pop("MESEN_BIN", None)
        binary = (args.native or default_binary()).resolve()
        if args.native:
            env["MESEN_BIN"] = str(binary)
        w = Witness(case, env, args.bin / "emucap-mcp")
        handle = None
        try:
            w.process.initialize()
            w.call("bootstrap")
            handle = w.launch_frozen("gba", rom)
            st = w.call("status")
            side = json.loads(binary.with_name("emucap-mesen-build.json").read_bytes())
            assert Path(handle["binary"]).resolve() == binary
            host = handle["host_build"]
            assert host["patchset_sha256"] == side["patchset_sha256"]
            inventory = side["runtime_components"]
            gen = (
                case
                / "home"
                / "sessions"
                / env["EMUCAP_PORT"]
                / "generations"
                / handle["launch_id"]
                / "emulators"
                / "mesen2"
            )
            core = staged_core(gen, inventory["native_core"])
            for f, d in [
                (core, inventory["native_core_sha256"]),
                (core.with_name("Mesen.dll"), inventory["managed_assembly_sha256"]),
                (binary, side["binary_sha256"]),
            ]:
                assert hashlib.sha256(f.read_bytes()).hexdigest() == d

            def visit(pc, w=w):
                w.call(
                    "set_breakpoint",
                    dict(
                        kind="exec",
                        memory_type="gbaMemory",
                        start=pc,
                        end=pc,
                        pause_on_hit=True,
                    ),
                )
                w.call("step", dict(unit="frames", count=2))
                assert any(e.get("pc") == pc for e in w.call("poll_events")["events"])
                w.call("clear_all_breakpoints")

            def writer(
                action,
                error=False,
                *,
                w=w,
                revision=st["capability_revision"],
                **params,
            ):
                return w.call(
                    "debug",
                    dict(
                        operation="gba_ewram_writer",
                        arguments=dict(action=action, **params),
                        known_capability_revision=revision,
                    ),
                    error=error,
                )

            if restoring:
                restore_path = stage_save(case, save)
                w.call("load_state", dict(path=restore_path))
            else:
                visit(BASE + 0xC0)
            writer("start", address=MIRROR, capacity=256)
            visit(BASE + (0x340 if restoring else 0x300))
            r = writer("finish")
            if not restoring:
                check_origin(r)
                mem = w.call(
                    "read_memory",
                    dict(memory_type="gbaMemory", address=0x03000100, length=8),
                )
                assert mem["hex"].lower() == "070000002a000000", mem
                w.call("save_state", dict(path=str(save)))
            else:
                [row] = r["executions"]
                assert row["opcode"] == RET and not any(
                    "writer" in b for b in row["service"]["bytes"]
                )
                assert r["cpu_writes"] == r["dma_writes"] == 0
                w.call("load_state", dict(path=restore_path))
                writer("start", address=WORD, capacity=1)
                w.call("step", dict(unit="instructions", count=12))
                assert "incomplete native" in str(writer("finish", error=True))
                writer("start", address=WORD, capacity=256)
                w.call("load_state", dict(path=restore_path))
                assert "active" in str(writer("finish", error=True))
                writer("start", address=WORD, capacity=256)
                w.call(
                    "write_memory",
                    dict(memory_type="gbaMemory", address=WORD, hex="1e"),
                )
                assert "no active" in str(writer("finish", error=True))
                # Stop after each decoder entry in the restored ROM call. One opening
                # falls after service of the selected EWRAM word and before its dispatch.
                for steps in range(1, 5):
                    w.call("load_state", dict(path=restore_path))
                    w.call("step", dict(unit="instructions", count=steps))
                    writer("start", address=WORD, capacity=256)
                    w.call("step", dict(unit="instructions", count=6))
                    pending = writer("finish")
                    matches = [
                        e for e in pending["executions"] if e["fetched_before_interval"]
                    ]
                    if matches:
                        [inflight] = matches
                        assert "service" not in inflight and inflight["opcode"] == RET
                        result["prefetched_at_opening"] = inflight
                        break
                else:
                    raise AssertionError(
                        "no independently serviced pipeline slot at opening"
                    )
            result[case.name] = dict(server=st["server_build"], host=host, receipt=r)
        finally:
            try:
                if handle:
                    w.call("stop", dict(launch_id=handle["launch_id"]))
            finally:
                w.process.close()
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native", type=Path)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(run(args, Path(tmp))))
