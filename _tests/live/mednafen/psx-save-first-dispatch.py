"""Compare the serialized R3000A pipeline to the first guest dispatch in a fresh launch."""

import argparse
from contextlib import contextmanager
import importlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from dispatch_window import dispatch_window
from host_identity import ROOT, file_digest, host_environment, verify_launch
from state_sections import StateSections

cop = importlib.import_module("psx-cop0-transitions")
BASE = cop.BASE


def firmware_fixture(root, software_irq=False):
    exe, fw, _ = importlib.import_module("psx-instruction-recording").fixture(root)
    bios = bytearray(512 * 1024)
    words = [
        0x3C0ABFC0,
        0x8D490100,
        0x10000003,
        0x252B0001,
        0,
        0,
        0x35480101,
        cop.jr(8),
        0,
    ]
    if software_irq:
        # BEV, IEc and IM0 allow Cause.IP0 to displace the instruction at +0x18.
        words = [
            0x3C080040,
            0x35080101,
            cop.mt(8, 12),
            0x24080100,
            0,
            cop.mt(8, 13),
            0x24150077,
        ]
    struct.pack_into(f"<{len(words)}I", bios, 0, *words)
    struct.pack_into("<I", bios, 0x100, 0x12345678)
    # A fetch fault redirects the CPU to this slow divider loop.
    struct.pack_into(
        "<6I",
        bios,
        0x180,
        0x2401000D,
        0x24020007,
        0x0022001B,
        0x00001812,
        0x1000FFFD,
        0x24210001,
    )
    for path in fw.glob("*.bin"):
        path.write_bytes(bios)
    return exe, fw, bios


@contextmanager
def launch(args, root, exe, fw, *, case=None):
    root.mkdir()
    env = host_environment(
        args.binary,
        import_root=case,
        export_root=case,
        EMUCAP_PORT=str(cop.free_port()),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_MEDNAFEN_FIRMWARE=str(fw),
    )
    w = cop.Witness(root, env, args.bin / "emucap-mcp")
    try:
        w.process.initialize()
        session = w.launch_frozen("psx", exe)
        try:
            verify_launch(session, args.binary)
            yield w
        finally:
            w.call("stop", {"launch_id": session["launch_id"]})
    finally:
        w.process.close()


def inspect(args, path, *options):
    return json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "inspect-psx-save", path, *options]
        )
    )


def source_save(w, path, offset):
    if offset is None:
        w.call("step", dict(count=1, unit="frames"))
    else:
        bp = w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="cpu",
                start=BASE + offset,
                end=BASE + offset,
                pause_on_hit=True,
            ),
        )["id"]
        w.call("step", dict(count=20, unit="instructions"))
        w.call("clear_breakpoint", dict(id=bp))
    before = w.call("get_state", dict(groups=["g0"]))
    w.call("save_state", dict(path=str(path)))
    after = w.call("get_state", dict(groups=["g0"]))
    for key in ("state", "processor_observation", "psx_exception_transitions"):
        assert before.get(key) == after.get(key), (key, before, after)
    return before["state"]


def check(args, folder, exe, fw, bios, offset):
    name = "frame" if offset is None else f"pc-{offset:x}"
    folder.mkdir()
    path = folder / "parked.mcs"
    with launch(args, folder / "source", exe, fw, case=folder) as w:
        state = source_save(w, path, offset)
    saved = inspect(args, path, "--bios", fw / "scph5501.bin")
    assert saved["pc"] == state["g0.PC"] and saved["next_pc"] == state["g0.NPC"]
    if offset is not None:
        assert saved["pc"] == BASE + offset, (name, saved)
    if offset == 8:
        assert (saved["load_target"], saved["load_value"], saved["gpr"][9]) == (
            9,
            0x12345678,
            0,
        )
    if offset == 12:
        assert (saved["branch_delay"], saved["next_pc"], saved["gpr"][9]) == (
            3,
            BASE + 24,
            0x12345678,
        )

    baseline = None
    for attempt in range(2):
        run = folder / f"restore-{attempt}"
        with launch(args, run, exe, fw, case=folder) as w:
            w.call("load_state", dict(path=str(path)))
            assert "restored_first_dispatch" not in w.call("get_state")
            if offset is None:
                receipt, _, digest, rows = dispatch_window(
                    w.call,
                    args.bin / "emucap",
                    run,
                    w.call("status"),
                    "next_frame_boundary",
                    "psx",
                    1,
                )
                first = rows[0]["payload"]
                assert first["ordinal"] == 0
            else:
                w.call("step", dict(count=3, unit="instructions"))
            state = w.call("get_state")
            observed = state["restored_first_dispatch"]
            assert (
                observed["ordinal"] == 0
                and observed["epoch"] == state["psx_exception_transitions"]["epoch"]
            )
            op = observed["alignment"]
            assert op["save_sha256"] == saved["save_sha256"] == file_digest(path)
            assert (
                op["bios_sha256"]
                == saved["bios_sha256"]
                == file_digest(fw / "scph5501.bin")
            )
            assert op["save_bytes"] == saved["save_bytes"] == path.stat().st_size
            assert op["opcode"] == struct.unpack_from("<I", bios, op["pc"] - BASE)[0]
            if offset in (0x101, 0x18):
                assert op["preceding_transitions"] == 1 and op["pc"] == BASE + 0x180
                code = 4 if offset == 0x101 else 0
                assert op["epc"] == saved["pc"] and (op["cause"] >> 2) & 31 == code
                transition = state["psx_exception_transitions"]["events"][0]
                assert transition["kind"] == (
                    "fetch_address_error" if offset == 0x101 else "interrupt"
                )
                assert transition["pc"] == saved["pc"]
                assert (
                    transition["handler"] == op["pc"]
                    and transition["next_cpu_ordinal"] == 0
                )
            else:
                for key in (
                    "pc",
                    "next_pc",
                    "branch_delay",
                    "gpr",
                    "hi",
                    "lo",
                    "sr",
                    "cause",
                    "epc",
                    "load_target",
                    "load_value",
                ):
                    assert op[key] == saved[key], (name, key, op, saved)
                assert op["preceding_transitions"] == 0
            if offset is None:
                for key in (
                    "pc",
                    "opcode",
                    "next_pc",
                    "branch_delay",
                    "load_target",
                    "load_value",
                    "hi",
                    "lo",
                    "sr",
                    "cause",
                    "epc",
                ):
                    assert first[key] == op[key]
                assert [first[f"gpr{i}"] for i in range(32)] == op["gpr"]
                assert op["clock_tick"] == rows[0]["clock"]["tick"]
            result = (op, digest if offset is None else None)
            if baseline is not None:
                assert result == baseline
            baseline = result
            w.call("step", dict(count=2, unit="instructions"))
            assert observed == w.call("get_state")["restored_first_dispatch"]
            w.call("reset")
            assert "restored_first_dispatch" not in w.call("get_state")
    print(
        name,
        hex(saved["pc"]),
        "->",
        hex(op["pc"]),
        "tick",
        op["clock_tick"],
        "preceding transitions",
        op["preceding_transitions"],
        "instructions",
        receipt["instruction_records"] if offset is None else 1,
        flush=True,
    )
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        exe, fw, bios = firmware_fixture(root)
        for offset in (8, 12, 0x101, None):
            path = check(args, root / str(offset), exe, fw, bios, offset)
        irq = root / "irq"
        irq.mkdir()
        irq_exe, irq_fw, irq_bios = firmware_fixture(irq, software_irq=True)
        check(args, irq / "pending", irq_exe, irq_fw, irq_bios, 0x18)
        mismatch = subprocess.run(
            [
                args.bin / "emucap",
                "inspect-psx-save",
                path,
                "--bios",
                irq_fw / "scph5501.bin",
            ],
            capture_output=True,
        )
        assert mismatch.returncode and b"PSX BIOS differs" in mismatch.stderr
        raw = StateSections(path.read_bytes())
        parked = inspect(args, path)
        raw.history = b""
        legacy = root / "raw.mcs"
        legacy.write_bytes(raw.encode())
        assert inspect(args, legacy)["gpr"] == parked["gpr"]
        corrupt = bytearray(path.read_bytes())
        corrupt[-1] ^= 1
        legacy.write_bytes(corrupt)
        result = subprocess.run(
            [args.bin / "emucap", "inspect-psx-save", legacy], capture_output=True
        )
        assert result.returncode and b"seal" in result.stderr


if __name__ == "__main__":
    main()
