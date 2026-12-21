"""Reproduce PS-X EXE dispatch and native pad bytes starting at independently inspected saves."""

import argparse
import copy
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

from host_identity import ROOT, file_digest

joint = importlib.import_module("psx-pad-archive")
pad = joint.pad
save = pad.save


def declare(args, root, path, exe, fw, phase):
    cli = args.bin / "emucap"
    parked = json.loads(
        subprocess.check_output(
            [cli, "inspect-psx-save", path, "--bios", fw / "scph5500.bin", "--exe", exe]
        )
    )
    assert (
        parked["content_sha256"] == file_digest(exe) and parked["source_phase"] == phase
    )
    with save.launch(args, root / "calibrate", exe, fw, case=root) as w:
        w.call("load_state", dict(path=str(path)))
        w.call("step", dict(unit="instructions", count=2))
        first = w.call("get_state")["restored_first_dispatch"]
        assert first["ordinal"] == 0
        a = first["alignment"]
        for k in (
            "source_phase",
            "source_frame",
            "direct_ports",
            "source_clock_tick",
            "save_bytes",
            "save_sha256",
            "bios_sha256",
            "content_sha256",
            "content_md5",
        ):
            assert parked[k] == a[k], (k, parked, a)
    return dict(
        path=str(path),
        bytes=path.stat().st_size,
        sha256=file_digest(path),
        alignment_frames=0,
        alignment=a,
    )


def capture(w, root, frames, plan, start=None):
    return joint.capture(
        w,
        root,
        "external_save_alignment" if start else "next_frame_boundary",
        frames,
        plan,
        save_start=start,
    )


def index(root, refs):
    manifests = [
        json.loads((Path(r["bundle_path"]) / "manifest.json").read_bytes())
        for r in refs
    ]
    assert manifests[0]["scope"]["origin"] == "external_save_alignment"
    s = dict(
        origin="external_save_alignment",
        f_start=manifests[0]["scope"]["f_start"],
        f_end=manifests[-1]["scope"]["f_end"],
    )
    p = root / "campaign.ndjson"
    p.write_text("".join(json.dumps(v) + "\n" for v in [s, *refs]))
    return p


def dense(args, root):
    root.mkdir()
    cli = args.bin / "emucap"
    exe, fw, n, _ = pad.fixture(root, dense=True, gated=True)
    path = root / "frame.mcs"
    with save.launch(args, root / "source", exe, fw, case=root) as w:
        w.call("step", dict(unit="frames", count=1))
        w.call(
            "write_memory", dict(memory_type="ram", address=pad.RAM + 0x200, hex="01")
        )
        before = w.call("get_state")["state"]
        cursor = w.call("get_state")["processor_observation"]["clock"]
        assert cursor["valid"] and cursor["domain"] == "psx.cpu_clock"
        w.call("save_state", dict(path=str(path)))
        assert cursor == w.call("get_state")["processor_observation"]["clock"]
        assert before == w.call("get_state")["state"]
    start = declare(args, root, path, exe, fw, "frame")
    assert start["alignment"]["source_clock_tick"] == cursor["value"]
    with save.launch(args, root / "natural", exe, fw, case=root) as w:
        folder = root / "natural"
        ref = capture(w, folder, 1, None, start)
        receipt = joint.verify(cli, ref)
        assert receipt["save_start"]["alignment"] == start["alignment"]
        end = receipt["psx_serial"]["closing"]
        k = end["port0_polls"]
        assert 0 < k < len(joint.WORDS)
    indices = []
    for side, plans in [
        ("split", [joint.WORDS[:k], joint.WORDS[k:]]),
        ("whole", [joint.WORDS]),
    ]:
        folder = root / side
        with save.launch(args, folder, exe, fw, case=root) as w:
            refs = [
                capture(
                    w, folder, 1 if side == "split" else 2, words, None if i else start
                )
                for i, words in enumerate(plans)
            ]
            wire = bytes(
                e["payload"]["pad_tx"]
                for e in joint.archive.event_stream(refs)
                if e["class"] == joint.BYTE
            )
            assert len(wire) == n == 350 and wire == b"".join(
                map(pad.expected, joint.WORDS)
            )
            assert pad.guest(w, n + 1) == wire + b"\xa5"
            indices.append(index(folder, refs))
    comp = json.loads(
        subprocess.check_output([cli, "compare-instruction-campaigns", *indices])
    )
    assert comp["first"]["psx_serial"]["replayed"] == 70
    print(
        "saved frame",
        comp["first"]["instruction_records"],
        "instructions, 70 polls, 350 bytes, first window",
        k,
        "polls",
        flush=True,
    )
    # The modified header byte is ignored by LoadEXE. Media admission must still distinguish it.
    other = root / "different.exe"
    data = bytearray(exe.read_bytes())
    data[0x60] ^= 1
    other.write_bytes(data)
    result = subprocess.run(
        [cli, "inspect-psx-save", path, "--exe", other], capture_output=True, text=True
    )
    assert result.returncode and "digest differs" in result.stderr, result.stderr
    with save.launch(args, root / "different-media", other, fw, case=root) as w:
        before = w.call("get_state")["state"]
        w.call("load_state", dict(path=str(path)), error=True)
        assert before == w.call("get_state")["state"]
    with save.launch(args, root / "wrong-opcode", exe, fw, case=root) as w:
        bad = copy.deepcopy(start)
        bad["alignment"]["opcode"] ^= 1
        joint.capture(
            w, root / "wrong-opcode", "external_save_alignment", 1, None, False, bad
        )


def queued(args, root, firmware=None):
    root.mkdir()
    # A cached EXE can execute enough idle branches after the transfer to fill the archive.
    exe, fw, n, locations = pad.fixture(root, idle_divisions=12 if firmware else 1)
    if firmware:
        fw = firmware
    path = root / "queued.mcs"
    with save.launch(args, root / "source", exe, fw, case=root) as w:
        base = pad.park_exe_entry(w) if firmware else save.BASE
        d = pad.keypad.cursor(w, "sio_final_bit_of_command_42")
        pad.plan(d, d("read_input_polls", {}), [0xD7EE])
        pad.park(w, base + locations["accepted"] - save.BASE)
        cursor = w.call("get_state")["processor_observation"]["clock"]
        assert cursor["valid"] and cursor["domain"] == "psx.cpu_clock"
        w.call("save_state", dict(path=str(path)))
    start = declare(args, root, path, exe, fw, "cpu")
    assert cursor["value"] == start["alignment"]["source_clock_tick"]
    hashes = []
    for i in range(2):
        folder = root / f"restore-{i}"
        with save.launch(args, folder, exe, fw, case=root) as w:
            ref = capture(w, folder, 1, [0xBFFF, 0xFFEF], start)
            r = joint.verify(args.bin / "emucap", ref)
            assert r["psx_serial"]["replayed"] == 2
            data = pad.guest(w, n + 1)
            assert (
                data
                == pad.expected(0xD7EE)
                + bytes.fromhex("ff41ffff41")
                + pad.expected(0xFFEF)
                + pad.expected(65535)
                + b"\xa5"
            ), data.hex()
            rows = [
                e["payload"]
                for e in joint.archive.event_stream([ref])
                if e["class"] == joint.BYTE
            ]
            assert [row["pad_tx"] for row in rows[:3]] == [0x5A, 0xEE, 0xD7]
            hashes.append(index(folder, [ref]))
    comp = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "compare-instruction-campaigns", *hashes]
        )
    )
    joint.tamper(args.bin / "emucap", ref, expected_error="inherited reply")
    print(
        "firmware EXE shifter" if firmware else "saved CPU shifter",
        comp["first"]["instruction_records"],
        "instructions, restored 5A EE D7, 2 fresh port 0 polls",
        flush=True,
    )


def exception(args, root, offset):
    root.mkdir()
    exe, fw, _ = save.firmware_fixture(root, software_irq=offset == 0x18)
    path = root / "exception.mcs"
    with save.launch(args, root / "source", exe, fw, case=root) as w:
        save.source_save(w, path, offset)
    start = declare(args, root, path, exe, fw, "cpu")
    a = start["alignment"]
    assert a["preceding_transitions"] == 1 and a["pc"] == save.BASE + 0x180
    with save.launch(args, root / "restore", exe, fw, case=root) as w:
        ref = capture(w, root / "restore", 1, [], start)
        r = joint.verify(args.bin / "emucap", ref)
        assert r["save_start"]["alignment"] == a
        print(
            "displaced first dispatch",
            hex(offset),
            hex(a["pc"]),
            a["clock_tick"],
            r["instruction_records"],
            flush=True,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument(
        "--firmware",
        type=Path,
        help="also test a saved EXE executing in RAM after BIOS startup",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        dense(args, root / "dense")
        queued(args, root / "queued")
        if args.firmware:
            queued(args, root / "firmware", args.firmware)
        for offset in (0x101, 0x18):
            exception(args, root / f"exception-{offset:x}", offset)
