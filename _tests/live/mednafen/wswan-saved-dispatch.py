"""Compare parked WonderSwan saves with the actual outer V30MZ fetch in another launch."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from host_identity import ROOT

keypad = importlib.import_module("wswan-keypad")
trace = importlib.import_module("wswan-instruction-recording")
fetch = importlib.import_module("wswan-cartridge-fetch")


def cli(args, path, rom, error=None):
    proc = subprocess.run(
        [args.bin / "emucap", "inspect-wswan-save", path, "--rom", rom],
        capture_output=True,
        text=True,
    )
    if error:
        assert proc.returncode and error in proc.stderr, proc.stderr
    else:
        proc.check_returncode()
        return json.loads(proc.stdout)


def save(args, w, path, rom, phase):
    before = w.call("get_state")
    w.call("save_state", dict(path=str(path)))
    after = w.call("get_state")
    assert (
        before["state"] == after["state"]
        and before["processor_observation"] == after["processor_observation"]
    )
    coord = cli(args, path, rom)
    assert (
        coord["source_phase"] == phase
        and coord["content_sha256"] == hashlib.sha256(rom.read_bytes()).hexdigest()
    )
    assert coord["save_sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
    assert (
        coord["source_clock_tick"] == before["processor_observation"]["clock"]["value"]
    )
    return coord


def step(w, unit="instructions", count=1):
    w.call("step", dict(unit=unit, count=count))


def compare(w, path, expected, unit="instructions", count=1):
    w.call("load_state", dict(path=str(path)))
    loaded = w.call("get_state")
    assert "restored_first_dispatch" not in loaded
    epoch = loaded["processor_observation"]["clock_epoch"]
    step(w, unit, count)
    receipt = w.call("get_state")["restored_first_dispatch"]
    assert receipt["ordinal"] == 0 and receipt["epoch"] == epoch
    r = receipt["alignment"]
    for key in (
        "regs",
        "segments",
        "banks",
        "pc",
        "ip",
        "flags",
        "rep_refetch",
        "content_sha256",
        "content_md5",
        "save_sha256",
        "save_bytes",
        "source_frame",
        "source_clock_tick",
        "source_phase",
    ):
        assert r[key] == expected[key], (key, r, expected)
    assert r["content_offset"] == expected["mapped_content_offset"]
    if r["content_offset"] is not None:
        assert r["opcode"] == expected["mapped_cartridge_byte"]
    print(
        expected["source_phase"],
        hex(r["pc"]),
        hex(r["opcode"]),
        r["content_offset"],
        "source tick",
        r["source_clock_tick"],
        "restored tick",
        r["clock_tick"],
        flush=True,
    )
    return r


def legacy_copy(source, dest):
    data = source.read_bytes()
    native = struct.unpack_from("<I", data, 20)[0] & 0x7FFFFFFF
    body = (
        data[:native]
        + b"ECHSTATE"
        + data[native + 8 : native + 72]
        + data[native + 120 : -32]
    )
    dest.write_bytes(body + hashlib.sha256(body).digest())


def run(args, out):
    rom = out / "latch.ws"
    keypad.cartridge(rom)
    # Different raw lengths give the same core MD5 after allocation padding.
    image = bytearray(rom.read_bytes())
    image[-2:] = bytes(2)
    rom.write_bytes(image[:-1])
    twin = out / "padded.ws"
    twin.write_bytes(image)
    path = out / "source" / "cpu.mcs"
    with keypad.launch(args, out / "source", rom) as w:
        step(w, count=5)
        a = save(args, w, path, rom, "cpu")
        assert (
            a["content_md5"] == hashlib.md5(image).hexdigest()
            and a["mapped_cartridge_byte"] == 0xE4
        )
    broken = out / "broken.mcs"
    b = bytearray(path.read_bytes())
    b[-1] ^= 1
    broken.write_bytes(b)
    cli(args, broken, rom, "seal")
    cli(args, path, twin, "digest differs")
    data = path.read_bytes()
    end = struct.unpack_from("<I", data, 20)[0] & 0x7FFFFFFF
    different = data[:end] + b"ECHWSFRM" + data[end + 8 : -32]
    wrong = out / "wrong-phase.mcs"
    wrong.write_bytes(different + hashlib.sha256(different).digest())
    cli(args, wrong, rom, "phase differs")
    with keypad.launch(args, out / "twin", twin) as w:
        before = w.call("get_state")
        w.call("load_state", dict(path=str(path)), error=True)
        assert (
            before["processor_observation"]
            == w.call("get_state")["processor_observation"]
        )
    with keypad.launch(args, out / "restore", rom) as w:
        r = compare(w, path, a)
        assert r["clock_tick"] == a["local_tick"]
        w.call("load_state", dict(path=str(path)))
        w.call("write_memory", dict(memory_type="physical", address=r["pc"], hex="e4"))
        step(w)
        changed = w.call("get_state")["restored_first_dispatch"]["alignment"]
        assert (
            changed["pc"] == r["pc"]
            and changed["opcode"] == 0xE4
            and changed["content_offset"] is None
        )
        legacy = out / "legacy.mcs"
        legacy_copy(path, legacy)
        cli(args, legacy, rom, "unmarked")
        w.call("load_state", dict(path=str(legacy)))
        step(w)
        assert "restored_first_dispatch" not in w.call("get_state")

    rom = out / "repeat.ws"
    trace.write_cartridge(rom, True)
    path = out / "rep-source" / "frame.mcs"
    idle = out / "rep-source" / "idle.mcs"
    with keypad.launch(args, out / "rep-source", rom) as w:
        step(w, "frames")
        f = save(args, w, path, rom, "frame")
        assert (
            f["rep_refetch"]
            and not f["halted"]
            and f["source_clock_tick"] > f["local_tick"]
        )
        step(w, "frames", 2)
        h = save(args, w, idle, rom, "frame")
        assert h["halted"]
    with keypad.launch(args, out / "rep-restore", rom) as w:
        r = compare(w, path, f, "frames")
        assert r["opcode"] == 0xF3 and r["clock_tick"] == f["local_tick"]
        w.call("load_state", dict(path=str(idle)))
        step(w, "frames")
        assert "restored_first_dispatch" not in w.call("get_state")

    rom = out / "banks.ws"
    fetch.cartridge(rom, "banks")
    origins = []
    with keypad.launch(args, out / "bank-source", rom) as w:
        for pc in (0x23000, 0x23000, 0x400):
            bp = w.call(
                "set_breakpoint",
                dict(
                    memory_type="cpu",
                    kind="exec",
                    start=pc & 65535,
                    end=pc & 65535,
                    pause_on_hit=True,
                ),
            )
            step(w, "frames")
            w.call("clear_breakpoint", dict(id=bp["id"]))
            path = out / "bank-source" / f"bank-{len(origins)}.mcs"
            c = save(args, w, path, rom, "cpu")
            assert c["pc"] == pc, c
            origins.append((path, c))
            step(w)
    with keypad.launch(args, out / "bank-restore", rom) as w:
        left, right, ram = [compare(w, path, c) for path, c in origins]
        assert left["opcode"] == right["opcode"] == 0x43 and [
            left["content_offset"],
            right["content_offset"],
        ] == [0x3000, 0x13000]
        assert ram["opcode"] == 0x90 and ram["content_offset"] is None


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-ws-saved-") as d:
        run(args, Path(d))
