"""Resolve native last writers via the managed debug operation in two independent launches."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from saved_recording_checks import stage_save
from support import default_binary, staged_core

cartridge = importlib.import_module("nes-wram-fetch").cartridge


def run(args, system, out):
    rom = out / "alias.nes"
    cartridge(rom)
    save = out / "origin" / "guest.mst"
    result = {}
    for phase in ("origin", "restore"):
        case = out / phase
        case.mkdir()
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(case / "home"),
        )
        env.pop("MESEN_BIN", None)
        if args.native:
            env["MESEN_BIN"] = str(args.native.resolve())
        w = Witness(case, env, args.bin / "emucap-mcp")
        launch = None
        try:
            w.process.initialize()
            w.call("bootstrap")
            launch = w.launch_frozen(system, rom)
            status = w.call("status")
            server = status["server_build"]
            binary = (args.native or default_binary()).resolve()
            assert Path(launch["binary"]).resolve() == binary
            side = json.loads(binary.with_name("emucap-mesen-build.json").read_bytes())
            host = launch["host_build"]
            inventory = side["runtime_components"]
            assert host["runtime_components"] == inventory
            digest = hashlib.sha256(
                json.dumps(inventory, sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest()
            assert (
                host["runtime_components_sha256"]
                == status["host_build"]["runtime_components_sha256"]
                == digest
            )
            gen = (
                case
                / "home"
                / "sessions"
                / env["EMUCAP_PORT"]
                / "generations"
                / launch["launch_id"]
                / "emulators"
                / "mesen2"
            )
            core = staged_core(gen, inventory["native_core"])
            for file, expected in [
                (core, inventory["native_core_sha256"]),
                (core.with_name("Mesen.dll"), inventory["managed_assembly_sha256"]),
                (binary, side["binary_sha256"]),
            ]:
                assert hashlib.sha256(file.read_bytes()).hexdigest() == expected
            assert host["patchset_sha256"] == side["patchset_sha256"]

            def visit(addr, w=w):
                w.call(
                    "set_breakpoint",
                    dict(
                        kind="exec",
                        memory_type="nesMemory",
                        start=addr,
                        end=addr,
                        pause_on_hit=True,
                    ),
                )
                w.call("step", dict(unit="frames", count=500))
                assert any(e.get("pc") == addr for e in w.call("poll_events")["events"])
                w.call("clear_all_breakpoints")

            def writer(action, *, error=False, w=w, **kwargs):
                return w.call(
                    "debug",
                    dict(
                        operation="nes_wram_writer",
                        known_capability_revision=w.call("status")[
                            "capability_revision"
                        ],
                        arguments=dict(action=action, **kwargs),
                    ),
                    error=error,
                )

            if phase == "restore":
                restore_path = stage_save(case, save)
                w.call("load_state", dict(path=restore_path))
            writer("start", address=0x200, capacity=16)
            visit(0x8100 if phase == "origin" else 0x8200)
            receipt = writer("finish")
            matches = receipt["matches"]
            if phase == "origin":
                assert (
                    receipt["known"] == 2
                    and receipt["unknown"] == 0
                    and receipt["observed"] == 4
                ), receipt
                assert [r["fetch"]["address"] for r in matches] == [0x200, 0x1200], (
                    receipt
                )
                assert [r["last_write"]["address"] for r in matches] == [
                    0x200,
                    0xA00,
                ], receipt
                assert [r["last_write"]["dispatch"]["pc"] for r in matches] == [
                    0x8009,
                    0x8016,
                ], receipt
                assert all(
                    r["last_write"]["value"] == r["fetch"]["opcode"] == 0xE8
                    for r in matches
                ), receipt
                w.call("save_state", dict(path=str(save)))
            else:
                assert (receipt["unknown"], receipt["known"], receipt["observed"]) == (
                    1,
                    1,
                    3,
                ), receipt
                assert (
                    "last_write" not in matches[0]
                    and matches[0]["fetch"]["address"] == 0x1A00
                ), receipt
                assert (
                    matches[1]["last_write"]["dispatch"]["pc"] == 0x8105
                    and matches[1]["fetch"]["opcode"] == 0xCA
                ), receipt
                w.call("load_state", dict(path=restore_path))
                writer("start", address=0x1A00, capacity=1)
                w.call("step", dict(unit="instructions", count=18))
                assert "incomplete" in str(writer("finish", error=True))
                writer("start", address=0x200, capacity=16)
                w.call(
                    "write_memory",
                    dict(memory_type="nesMemory", address=0x200, hex="ca"),
                )
                assert "interval" in str(writer("finish", error=True))
                writer("start", address=0x200, capacity=16)
                w.call("load_state", dict(path=restore_path))
                assert "interval" in str(writer("finish", error=True))
            receipt["host_build"] = dict(
                source=str(binary),
                patchset_sha256=host["patchset_sha256"],
                runtime_components_sha256=digest,
                **inventory,
            )
            receipt["server_build"] = server
            result[phase] = receipt
        finally:
            try:
                if launch:
                    w.call("stop", dict(launch_id=launch["launch_id"]))
            finally:
                w.process.close()
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--native", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(run(args, "nes", Path(tmp))), flush=True)
