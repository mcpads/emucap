"""Verify NES and GBA execution provenance across real Mesen recording boundaries."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port
from ram_writer_checks import verify
from saved_recording_checks import sha, stage_save
from support import default_binary, staged_core

FIRST = "launch_first_instruction"
NEXT = "next_frame_boundary"


def fixture(out, system):
    if system == "gba":
        return importlib.import_module("gba-ewram-writer").fixture(out, archive=True)
    rom = out / "mirrors.nes"
    importlib.import_module("nes-wram-fetch").cartridge(rom, repeat=True)
    return None, rom


def uxrom(out, rom):
    # Duplicate the 16 KiB bank and select mapper 2. Keep the reset path identical.
    data = bytearray(rom.read_bytes())
    data[4], data[6] = 2, 0x20
    data[16:16] = data[16 : 16 + 16384]
    path = out / "unsupported.nes"
    path.write_bytes(data)
    return path


def check_host(args, env, handle, status):
    binary = (args.native or default_binary()).resolve()
    side = json.loads(binary.with_name("emucap-mesen-build.json").read_bytes())
    host = handle["host_build"]
    assert not handle["display"] and Path(handle["binary"]).resolve() == binary
    assert host["patchset_sha256"] == side["patchset_sha256"]
    components = side["runtime_components"]
    digest = hashlib.sha256(
        json.dumps(components, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    assert host["runtime_components"] == components
    assert (
        host["runtime_components_sha256"]
        == status["host_build"]["runtime_components_sha256"]
        == digest
    )
    session = (
        Path(env["EMUCAP_EMU_HOME"])
        / "sessions"
        / env["EMUCAP_PORT"]
        / "generations"
        / handle["launch_id"]
        / "emulators"
        / "mesen2"
    )
    core = staged_core(session, components["native_core"])
    assert sha(core) == components["native_core_sha256"]
    assert sha(core.with_name("Mesen.dll")) == components["managed_assembly_sha256"]
    assert sha(binary) == side["binary_sha256"]
    return digest


def record(w, classes, component_digest, origin=NEXT, frames=1, *, limit_events=False):
    limits = dict(max_host_ms=120000)
    if limit_events:
        limits["max_events"] = 4
    result = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=w.call("status")["capability_revision"],
            arguments=dict(
                origin=origin,
                frames=frames,
                output_root=str(w.out),
                event_classes=classes,
                limits=limits,
            ),
        ),
    )
    if limit_events:
        assert (
            result["integrity"] == "lossy"
            and result["execution_outcome"] == "loss_detected"
        ), result
    else:
        assert result["integrity"] == "complete", result
    path = Path(result["bundle_path"]) / "manifest.json"
    assert sha(path) == result["manifest_sha256"]
    manifest = json.loads(path.read_bytes())
    assert manifest["runtime"]["runtime_components_sha256"] == component_digest
    assert manifest["scope"]["origin"] == origin
    return {k: result[k] for k in ("bundle_path", "manifest_sha256")}


def save_in_loop(w, system):
    pc = 0x02000100 if system == "gba" else 0x8200
    w.call(
        "set_breakpoint",
        dict(
            kind="exec",
            memory_type=system + "Memory",
            start=pc,
            end=pc,
            pause_on_hit=True,
        ),
    )
    w.call("step", dict(unit="frames", count=2))
    assert any(e.get("pc") == pc for e in w.call("poll_events")["events"])
    w.call("clear_all_breakpoints")
    w.call("save_state", dict(path=str(w.out / "loop.mst")))


def capture(args, case, phase, bios, rom, classes):
    case.mkdir(mode=0o700)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(case / "home"),
    )
    for name in (
        "MESEN_BIN",
        "EMUCAP_MEMORY_IMPORT_ROOT",
        "EMUCAP_EXPORT_ROOT",
        "EMUCAP_SESSION_ID",
    ):
        env.pop(name, None)
    if args.native:
        env["MESEN_BIN"] = str(args.native.resolve())
    if bios:
        env["EMUCAP_GBA_BIOS"] = str(bios)
    w = Witness(case, env, args.bin / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        build = w.call("bootstrap")["server_build"]
        if args.expected_build:
            assert build == args.expected_build, build
        plan = w.call("launch_plan", dict(system=args.system, content_path=str(rom)))
        assert plan["ready_to_launch"], plan
        profile = "repeatable" if args.system == "nes" and phase != "uxrom" else None
        handle = w.launch_frozen(args.system, rom, execution_profile=profile)
        st = w.call("status")
        assert st["server_build"] == st["emulator_build"] == build
        digest = check_host(args, env, handle, st)
        active = {c["id"] for c in st["recording_capability"]["event_classes"]}
        if phase == "uxrom":
            assert (
                active.isdisjoint(classes[1:3])
                and "nes_wram_writer" not in st["methods"]
            )
            return []
        assert set(classes) <= active
        if profile:
            assert handle["execution_profile"]["id"] == "mesen_nes_repeatable"
        if phase == "restored":
            save = case.parent / "whole" / "loop.mst"
            w.call("load_state", dict(path=stage_save(case, save)))
            w.call("resume")
            return [record(w, classes, digest)]
        if phase == "whole":
            first = record(w, classes, digest, FIRST, 2)
            extra = record(w, classes, digest)
            windows = [first, extra]
            if args.system == "nes":
                windows.append(record(w, classes, digest))
            save_in_loop(w, args.system)
            return windows
        first = record(w, classes, digest, FIRST)
        second = record(w, classes, digest)
        if args.system == "gba":
            ram = w.call(
                "read_memory",
                dict(memory_type="gbaMemory", address=0x03000100, length=12),
            )
            assert ram["hex"].lower() == "070000002a00000007000000", ram
        # A same-value edit must still advance the host-write generation.
        addr = 0x02000100 if args.system == "gba" else 0x200
        byte = "fe" if args.system == "gba" else "ca"
        target = dict(memory_type=args.system + "Memory", address=addr)
        assert w.call("read_memory", dict(target, length=1))["hex"].lower() == byte
        w.call("write_memory", dict(target, hex=byte))
        edited = record(w, classes, digest)
        clipped = record(w, classes, digest, limit_events=True)
        # A dropped block must release the native writer. Reuse both modes
        # before stopping this generation.
        operation = "gba_ewram_writer" if args.system == "gba" else "nes_wram_writer"
        for arguments in [
            dict(action="start", address=addr, capacity=64),
            dict(action="cancel"),
        ]:
            status = w.call("status")
            assert status["state"] == "frozen"
            w.call(
                "debug",
                dict(
                    operation=operation,
                    known_capability_revision=status["capability_revision"],
                    arguments=arguments,
                ),
            )
        recovered = record(w, classes, digest)
        return [first, second, edited, clipped, recovered]
    finally:
        try:
            if handle:
                stop = w.call("stop", dict(launch_id=handle["launch_id"]))
                assert (
                    stop["stopped"]
                    and stop["runtime_instance"]["process_state"] == "exited"
                )
        finally:
            w.process.close()


def main():
    if not __debug__:
        raise RuntimeError("This witness requires assertions")
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--native", type=Path)
    p.add_argument("--expected-build")
    p.add_argument("--system", choices=("nes", "gba"), required=True)
    p.add_argument(
        "--output", type=Path, required=True, help="Fresh private output directory"
    )
    args = p.parse_args()
    out = args.output.resolve()
    out.mkdir(mode=0o700)
    bios, rom = fixture(out, args.system)
    prefix = "gba_ewram" if args.system == "gba" else "nes_wram"
    classes = [
        "frame_boundary",
        prefix + "_bus_block",
        prefix + "_writer_fence",
        "frame_completed",
    ]
    refs = {}
    for phase in ("split", "whole", "restored"):
        refs[phase] = capture(args, out / phase, phase, bios, rom, classes)
        (out / phase / "refs.json").write_text(json.dumps(refs[phase]))
    if args.system == "nes":
        capture(args, out / "uxrom", "uxrom", None, uxrom(out, rom), classes)
    results = verify(args.bin / "emucap", out, prefix, refs)
    (out / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps(results, sort_keys=True))


if __name__ == "__main__":
    main()
