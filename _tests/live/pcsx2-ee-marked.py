#!/usr/bin/env python3
"""Compare an original EE VSync with independent calibration, split and continuous saved recordings."""
import argparse
from contextlib import contextmanager
from importlib import import_module
import hashlib
import json
import io
import zipfile
import os
from pathlib import Path
import struct
import shutil
import subprocess
import sys
import tempfile

from observation_speed import ROOT, Witness, free_port
from instruction_block import decoded_rows

sys.path.insert(0, str(ROOT / "_tests/live/dolphin"))
from saved_dispatch import calibrate, debug, index, packet, write_packet

BLOCK = "ps2_ee_instruction_block"
FENCE = "ps2_ee_instruction_fence"
SAVED = "ps2_ee_save_fence"


@contextmanager
def launch(a, folder, game, *, elf_entry=False):
    folder.mkdir()
    with tempfile.TemporaryDirectory(prefix="ee-", dir="/tmp") as home:
        env = dict(
            os.environ,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=home,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PCSX2_BIOS=str(a.bios),
            EMUCAP_PCSX2_EE_ENGINE="interpreter",
        )
        if a.native:
            env["EMUCAP_PCSX2_BIN"] = str(a.native)
            env["EMUCAP_PCSX2_BRIDGE_BIN"] = str(a.bin / "emucap-pcsx2-bridge")
        w = Witness(folder, env, binary=a.bin / "emucap-mcp")
        session = None
        try:
            w.process.initialize()
            plan = w.call("launch_plan", dict(system="ps2", content_path=str(game)))
            assert plan["ready_to_launch"], plan
            session = w.call(
                "launch",
                {
                    **plan["preferred_launcher"]["args"],
                    **({"execution_profile":"pcsx2_elf_entry","start_frozen":True} if elf_entry else {}),
                    "display": False,
                    "sound": False,
                },
            )
            if w.call("status")["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})
            status = w.call("status")
            assert SAVED in {
                c["id"] for c in status["recording_capability"]["event_classes"]
            }, status
            yield w
        finally:
            for log in Path(home).rglob("emuLog.txt"):
                shutil.copyfile(log, folder / "emuLog.txt")
            try:
                if session:
                    w.call("stop", {"launch_id": session["launch_id"]})
            finally:
                w.process.close()


def capture(w, folder, n, decl=None, refuse=False):
    ref = debug(
        w,
        "record_window",
        dict(
            origin="external_save_alignment" if decl else "next_frame_boundary",
            frames=n,
            event_classes=[
                "frame_boundary",
                BLOCK,
                SAVED if decl else FENCE,
                "frame_completed",
            ],
            output_root=str(folder),
            limits={"max_host_ms": 120000},
            **({"save_start": decl} if decl else {})
        ),
    )
    if refuse:
        assert (
            ref["integrity"] != "complete" and ref["cleanup"]["hooks"] == "released"
        ), ref
        return ref
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    return ref


def title_elf(path):
    """Read the root BOOT2 executable from a test ISO9660 disc."""
    with path.open("rb") as f:
        f.seek(16 * 2048)
        pvd = f.read(2048)
        assert pvd[:7] == b"\x01CD001\x01"
        sector, size = (
            struct.unpack_from("<I", pvd, 158)[0],
            struct.unpack_from("<I", pvd, 166)[0],
        )
        f.seek(sector * 2048)
        root = f.read(size)
        files = {}
        off = 0
        while off < len(root):
            n = root[off]
            if not n:
                off = (off // 2048 + 1) * 2048
                continue
            r = root[off : off + n]
            off += n
            name = r[33 : 33 + r[32]].decode("ascii").split(";")[0].upper()
            files[name] = (
                struct.unpack_from("<I", r, 2)[0] * 2048,
                struct.unpack_from("<I", r, 10)[0],
            )
        where, length = files["SYSTEM.CNF"]
        f.seek(where)
        cnf = f.read(length).decode("ascii")
        name = next(
            line.split("=", 1)[1]
            .strip()
            .replace("/", chr(92))
            .split(chr(92))[-1]
            .split(";")[0]
            .upper()
            for line in cnf.splitlines()
            if line.partition("=")[0].strip().upper() == "BOOT2"
        )
        where, length = files[name]
        assert length < 64 * 1024 * 1024
        f.seek(where)
        elf = f.read(length)
    return name, elf


def title_program(path):
    name, elf = title_elf(path)
    assert elf[:6] == b"\x7fELF\x01\x01"
    phoff = struct.unpack_from("<I", elf, 28)[0]
    size, count = struct.unpack_from("<HH", elf, 42)
    loads = []
    for i in range(count):
        kind, offset, va, _, length, _, flags, _ = struct.unpack_from(
            "<8I", elf, phoff + i * size
        )
        if kind == 1 and flags & 1:
            loads.append((va, elf[offset : offset + length]))
    return name, loads


def scan(ref, fixture=False, program=None):
    path = Path(ref["bundle_path"])
    m = json.loads((path / "manifest.json").read_text())
    fields = {}
    first = None
    count = 0
    guest_words = set()
    scalar = import_module("pcsx2-ee-recording")
    for part in sorted((path / "events").glob("*.ndjson")):
        with part.open() as inp:
            for line in inp:
                e = json.loads(line)
                if e["class"] != BLOCK:
                    continue
                b = bytes.fromhex(e["payload"]["block_hex"])
                magic, width, rows, ordinal, tick = struct.unpack_from("<4sHHQQ", b)
                assert (magic, width, tick) == (b"EIB1", 292, e["clock"]["tick"])
                if first is None:
                    first = (tick, b[24 : 24 + 4 * width].hex())
                h = fields.setdefault(e["frame"], hashlib.sha256())
                h.update(b[:8])
                h.update(b[16:])
                if fixture and len(guest_words) < 5:
                    for _, _, state in decoded_rows(e, 292):
                        pc, op, delay = struct.unpack_from("<3Q", state)
                        if scalar.LOOP <= pc < scalar.LOOP + 24:
                            i = (pc - scalar.LOOP) // 4
                            assert (
                                op == scalar.WORDS[i]
                                and delay == int(i in (1, 5))
                                and i != 3
                            )
                            assert struct.unpack_from(
                                "<2Q", state, 8 * (3 + 12 * 2)
                            ) == (scalar.LO, scalar.HI)
                            guest_words.add((pc, op))
                if program and len(guest_words) < 8:
                    pc, op = struct.unpack_from("<2Q", b, 24)
                    for va, data in program:
                        if va <= pc <= va + len(data) - 4 and data[
                            pc - va : pc - va + 4
                        ] == struct.pack("<I", op):
                            guest_words.add((pc, op))
                count += rows
    assert count and first
    if fixture:
        assert len(guest_words) == 5, guest_words
    if program:
        assert guest_words, "captured no matching retail BOOT2 PT_LOAD word"
    return m, dict(
        guest_words=sorted(guest_words),
        fields={k: h.hexdigest() for k, h in fields.items()},
        first=first,
        count=count,
        manifest=ref["manifest_sha256"],
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("output", "bios", "bin", "repo", "native", "content"):
        p.add_argument(
            "--" + key, type=Path, required=key in ("output", "bios", "bin", "repo")
        )
    p.add_argument("--field", type=int, default=240)
    a = p.parse_args()
    work = a.output.resolve()
    work.mkdir(parents=True, exist_ok=False)
    cli = a.bin / "emucap"

    def command(*args):
        return json.loads(subprocess.check_output([cli, *args]))

    game = a.content or work / "dispatch.elf"
    if not a.content:
        import_module("pcsx2-ee-recording").fixture(game)
    pending = work / "pending.p2s"
    final = work / "final.p2s"
    with launch(a, work / "source", game) as w:
        f = w.call("status")["recording"]["frame"]
        while f < a.field:
            w.call("step", {"unit": "frames", "count": min(60, a.field - f)})
            f = w.call("status")["recording"]["frame"]
        if not a.content:
            guest = import_module("pcsx2-ee-recording")
            words = struct.pack("<6I", *guest.WORDS).hex()
            for _ in range(20):
                read = w.call(
                    "read_memory",
                    {"address": guest.LOOP, "length": 24, "memory_type": "ee"},
                )
                if read["hex"] == words:
                    break
                w.call("step", {"unit": "frames", "count": 60})
            else:
                raise AssertionError(
                    "generated ELF has not installed its known branch loop"
                )
        ordinary = work / "ordinary.p2s"
        w.call("save_state", {"path": str(ordinary)})
        w.call("save_state", {"path": str(pending), "mark_external_origin": True})
        calibrate(w, pending, final, fail=True)
        mapped = (
            title_program(game) if a.content and game.suffix.lower() == ".iso" else None
        )
        _, base = scan(
            capture(w, work, 2),
            fixture=not a.content,
            program=mapped[1] if mapped else None,
        )
        pm, _ = packet(pending, b"PSEEP001")
        for c, live in zip(pm["cards"], w.call("status")["mounted_media"], strict=True):
            assert (
                live["guest_present"]
                and c["sha256"]
                == hashlib.sha256(Path(live["path"]).read_bytes()).hexdigest()
            )
        w.call("load_state", {"path": str(ordinary)})
        rejected = work / "ordinary-marked.p2s"
        w.call(
            "save_state",
            {"path": str(rejected), "mark_external_origin": True},
            error=True,
        )
        assert not rejected.exists()
    with launch(a, work / "calibrate", game) as w:
        answer = calibrate(w, pending, final)
        assert answer["status"] == "calibrated", answer
    marker, raw = packet(final, b"PSEES001")
    decl = command("inspect-ps2-save", final)
    forged_fence = work / "wrong-tick.p2s"
    write_packet(
        forged_fence,
        dict(marker, opening_tick=marker["opening_tick"] - 1),
        raw,
        b"PSEES001",
    )
    assert subprocess.run(
        [cli, "inspect-ps2-save", forged_fence], capture_output=True
    ).returncode
    # Rehash both declarations around an altered raw fence. The separate native
    # CPU register bank inside the ZIP still supplies the actual parked PC.
    rebound = io.BytesIO()
    with zipfile.ZipFile(io.BytesIO(raw)) as src, zipfile.ZipFile(rebound, "w") as dst:
        for member in src.infolist():
            data = src.read(member)
            if member.filename == "EmuCap EE VSync Origin v1.bin":
                data = (
                    data[:32] + struct.pack("<I", marker["parked_pc"] ^ 4) + data[36:]
                )
            dst.writestr(member, data)
    changed = rebound.getvalue()
    counterfeit = work / "wrong-native.p2s"
    write_packet(
        counterfeit,
        dict(
            marker,
            parked_pc=marker["parked_pc"] ^ 4,
            state_bytes=len(changed),
            state_sha256=hashlib.sha256(changed).hexdigest(),
        ),
        changed,
        b"PSEES001",
    )
    verdict = subprocess.run(
        [cli, "inspect-ps2-save", counterfeit], capture_output=True, text=True
    )
    assert verdict.returncode and "serialized EE registers" in verdict.stderr, verdict
    assert (marker["first_tick"], marker["first_cells_le"]) == base["first"]
    bad = work / "wrong-first.p2s"
    cells = bytearray.fromhex(marker["first_cells_le"])
    cells[24 + 16] ^= 1
    write_packet(bad, dict(marker, first_cells_le=cells.hex()), raw, b"PSEES001")
    forged = command("inspect-ps2-save", bad)
    indexes = []
    results = []
    for tag, parts in (("split", (1, 1)), ("whole", (2,))):
        d = work / tag
        with launch(a, d, game) as w:
            if tag == "whole":
                frame = w.call("status")["recording"]["frame"]
                while frame <= marker["saved_frame"] + 2:
                    w.call(
                        "step",
                        dict(
                            unit="frames",
                            count=min(60, marker["saved_frame"] + 3 - frame),
                        ),
                    )
                    frame = w.call("status")["recording"]["frame"]
                before_backward_restore = frame
            refs = []
            mans = []
            counts = []
            for i, n in enumerate(parts):
                r = capture(w, d, n, decl if i == 0 else None)
                m, verdict = scan(r)
                assert verdict["fields"] == {
                    k: base["fields"][k] for k in verdict["fields"]
                }
                strict = command(
                    "verify-instruction-trace",
                    r["bundle_path"],
                    "--manifest-sha256",
                    r["manifest_sha256"],
                )
                assert strict["instruction_records"] == verdict["count"]
                refs.append(r)
                mans.append(m)
                counts.append(verdict["count"])
            assert sum(counts) == base["count"]
            indexes.append(index(d, refs, mans))
            results.append(counts)
            if tag == "split":
                capture(w, d, 1, forged, refuse=True)
    with launch(a, work / "changed-card", game) as w:
        slots = w.call("status")["mounted_media"]
        path = Path(slots[0]["path"])
        with path.open("r+b") as card:
            card.seek(64)
            value = card.read(1)[0]
            card.seek(64)
            card.write(bytes([value ^ 1]))
        denied = work / "changed-card-output.p2s"
        calibrate(w, pending, denied, fail=True)
        assert not denied.exists()
    compared = command("compare-instruction-campaigns", *indexes)
    assert compared["first"]["instruction_records"] == base["count"]
    (work / "result.json").write_text(
        json.dumps(
            dict(
                saved_frame=marker["saved_frame"],
                whole_frame_before_restore=before_backward_restore,
                opening_tick=marker["opening_tick"],
                first_tick=marker["first_tick"],
                pc=marker["parked_pc"],
                counts=results,
                dispatch_sha256=compared["dispatch_sha256"],
                save_sha256=decl["sha256"],
                same_source_rejected=True,
                changed_card_rejected=True,
                card_identities=marker["cards"],
                guest_words=base["guest_words"],
                boot2=mapped[0] if mapped else None,
                wrong_first_failed=True,
            ),
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
