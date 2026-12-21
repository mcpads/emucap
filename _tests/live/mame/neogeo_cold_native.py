#!/usr/bin/env python3
"""Read every installed native 68000 decoder row from reset. Retain only compact hashes."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import struct
import subprocess
import tempfile
import threading
import zipfile

HERE = Path(__file__).resolve().parent
ROW = struct.Struct("<QQIHH72x")


def verify(pipe, frames, window_frames, packed_oracle):
    state_hash, ram_hash = hashlib.sha256(), hashlib.sha256()
    packed_hash = hashlib.sha256(b"emucap-guest-dispatch-v1\0") if packed_oracle else None
    partitions = []
    window_open = None
    previous = opening = closing = None
    ordinal = tick = 0
    fields = rtes = changes = title = bios = 0
    first = last_ram = first_title = None
    checkpoints = {}
    vector = None
    irqs = {}
    irq_hash = hashlib.sha256()
    last_ack = None
    for line in pipe:
        key, _, data = line.rstrip(b"\n").partition(b" ")
        if key == b"V":
            assert vector is None
            vector = [int(w, 16) for w in data.split()]
        elif key == b"O":
            assert opening is None and vector
            opening = tuple(map(int, data.split()))
            assert opening == (previous or (0, 0, 0, 1))
            if window_open is None:
                window_open = opening
            field, ordinal, tick, epoch = opening
            assert field == fields
            state_hash.update(struct.pack("<4Q", *opening))
        elif key == b"I":
            ack_field, address, value, mask = [int(w,16) for w in data.split()]
            assert opening and not closing and ack_field == field and 0xfffff2 <= address <= 0xffffff
            irq_hash.update(struct.pack("<4Q",ack_field,address,value,mask))
            tag = f"{address:06x}/{value:04x}/{mask:04x}"
            irqs[tag] = irqs.get(tag,0) + 1
            last_ack = [ack_field,address,value,mask]
        elif key == b"C":
            assert opening and not closing
            closing = tuple(map(int, data.split()))
            assert (
                closing[0] == field + 1
                and closing[1] == ordinal + closing[4]
                and closing[3] == epoch
            )
            state_hash.update(struct.pack("<5Q", *closing))
        elif key == b"P":
            assert closing
            raw = bytes.fromhex(data.decode("ascii"))
            assert raw and len(raw) % 96 == 0 and len(raw) <= 256 * 96
            state_hash.update(raw)
            for offset, (index, t, pc, opcode, sr) in enumerate(ROW.iter_unpack(raw)):
                if packed_hash:
                    packed_hash.update(struct.pack("<QQIII",field,t,pc,opcode,sr))
                    packed_hash.update(raw[offset*96+24:(offset+1)*96])
                assert index == ordinal and tick <= t <= closing[2]
                if first is None:
                    assert (
                        pc == vector[1]
                        and sr == 0x2700
                        and int.from_bytes(raw[84:88], "little") == vector[0]
                    )
                    first = [index, t, pc, opcode, sr]
                if pc < 0x100000:
                    title += 1
                    if first_title is None:
                        first_title = [field, index, t, pc, opcode]
                if 0xC00000 <= pc < 0xC80000:
                    bios += 1
                rtes += opcode == 0x4E73
                ordinal += 1
                tick = t
        elif key == b"R":
            assert closing and ordinal == closing[1]
            ram = bytes.fromhex(data.decode())
            assert len(ram) == 256
            changes += int(last_ram is not None and ram != last_ram)
            last_ram = ram
            ram_hash.update(ram)
            fields += 1
            if fields in {1, 60, 500, 1200, 1800, 3600}:
                checkpoints[fields] = [
                    ordinal,
                    tick,
                    rtes,
                    changes,
                    title,
                    bios,
                    state_hash.hexdigest(),
                ]
            if fields % window_frames == 0 or fields == frames:
                if partitions:
                    assert partitions[-1][1] == window_open
                partitions.append((window_open, closing[:4]))
                window_open = None
            previous = closing[:4]
            opening = closing = None
        else:
            assert key == b"E" and fields == frames and not opening
            return dict(
                frames=fields, windows=len(partitions), window_frames=window_frames,
                partition_seams=len(partitions)-1,
                opening_vector=vector,
                first=first,
                closing=previous,
                instruction_sha256=state_hash.hexdigest(),
                packed_dispatch_sha256=packed_hash.hexdigest() if packed_hash else None,
                ram_sha256=ram_hash.hexdigest(),
                acknowledge_counts=irqs, last_ack=last_ack, acknowledge_sha256=irq_hash.hexdigest(),
                changed_ram_fields=changes,
                rtes=rtes,
                program_area_rows=title,
                bios_rows=bios,
                first_program_area_row=first_title,
                checkpoints=checkpoints,
            )
    raise ValueError("emulator exited before the terminal frame")


def run(args, work):
    scripts = work / "plugins"
    scripts.mkdir()
    shutil.copy2(args.plugins / "boot.lua", scripts)
    shutil.copytree(HERE / "neogeo_cold_plugin", scripts / "neogeo_cold_plugin")
    pipe = work / "rows.pipe"
    os.mkfifo(pipe)
    cmdfile = work / "run.cmd"
    cmdfile.write_text("go\n")
    driver = {
        "mvs": [args.media.stem],
        "aes": ["aes", "-cart", args.media.stem, "-bios", "japan"],
        "cd": ["neocdz", "-cdrom", str(args.media), "-bios", "official"],
    }[args.system]
    cmd = [
        args.native,
        *driver,
        "-rompath",
        f"{args.bios.parent};{args.media.parent}",
        "-hashpath",
        args.hash_dir,
        "-debug",
        "-debugger",
        "none",
        "-debugscript",
        cmdfile,
        "-pluginspath",
        f"{scripts};{args.plugins}",
        "-plugins",
        "-plugin",
        "neogeo_cold_plugin",
        "-videodriver",
        "dummy",
        "-video",
        "none",
        "-sound",
        "none",
        "-noreadconfig",
        "-nothrottle",
        "-skip_gameinfo",
        "-rtc",
        "20000101000000",
        "-seconds_to_run",
        str(args.frames // 40 + 5),
    ]
    log = work / "emulator.log"
    read_fd = os.open(pipe, os.O_RDONLY | os.O_NONBLOCK)
    hold = os.open(pipe, os.O_WRONLY | os.O_NONBLOCK)
    os.set_blocking(read_fd, True)
    with (
        os.fdopen(read_fd, "rb") as rows,
        log.open("wb") as out,
        subprocess.Popen(
            cmd,
            cwd=work,
            env=dict(
                os.environ,
                TZ="UTC",
                EMUCAP_NEO_COLD_PIPE=str(pipe),
                EMUCAP_NEO_COLD_FRAMES=str(args.frames),
                EMUCAP_NEO_PAGE_ROWS=str(args.page_rows),
            ),
            stdout=out,
            stderr=subprocess.STDOUT,
        ) as proc,
    ):
        # A launch error closes the last writer and delivers EOF to the waiting reader.
        def unblock():
            proc.wait()
            os.close(hold)

        threading.Thread(target=unblock, daemon=True).start()
        try:
            result = verify(rows, args.frames, args.window_frames, args.packed_oracle)
            assert proc.wait(timeout=30) == 0
        except BaseException:
            proc.kill()
            print(log.read_text(errors="replace")[-1200:])
            raise
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", choices=["mvs", "aes", "cd"], required=True)
    for name in ["native", "bios", "media", "hash-dir", "plugins", "output"]:
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--packed-oracle", action="store_true", help="also compute the canonical packed full-state campaign SHA from native rows")
    p.add_argument("--window-frames", type=int, default=12)
    p.add_argument("--page-rows", type=int, default=256)
    a = p.parse_args()
    assert 1 <= a.page_rows <= 256 and 1 <= a.window_frames <= 3600
    assert 1 <= a.frames <= 3600
    with tempfile.TemporaryDirectory(prefix="neo-cold-native-") as temp:
        result = run(a, Path(temp))
    result["driver"] = a.system
    result["page_rows"] = a.page_rows
    if a.system == "cd":
        tracks = [shlex.split(line)[1] for line in a.media.read_text().splitlines() if line.strip().startswith("FILE ")]
        assert tracks
        result["tracks"] = []
        for index, name in enumerate(tracks):
            track = a.media.parent / name
            with track.open("rb") as f:
                result["tracks"].append([index, track.stat().st_size, hashlib.file_digest(f, "sha256").hexdigest()])
    for k in ["native", "bios", "media"]:
        with getattr(a, k).open("rb") as f:
            result[k + "_sha256"] = hashlib.file_digest(f, "sha256").hexdigest()
    # Link the first observed low-program-space word back to the retained stock media.
    field, ordinal, tick, pc, word = result["first_program_area_row"] or (None,)*5
    source = None
    if pc is not None and a.system != "cd" and a.media.stem == "neobombe":
        with zipfile.ZipFile(a.media) as z:
            source = z.read("093-p1.p1"), "093-p1.p1", "little"
    if pc is not None and a.system == "cd":
        from neogeo_sound_recording import disc_program
        data_track = a.media.parent / tracks[0]
        if b"MAIN_PRG.PRG,0,000000" in disc_program(data_track, "IPL.TXT").splitlines():
            source = disc_program(data_track, "MAIN_PRG.PRG"), "MAIN_PRG.PRG", "big"
    if source:
        program, member, endian = source
        assert len(program) >= pc + 2 and int.from_bytes(program[pc:pc+2], endian) == word
        result["first_program_word"] = dict(member=member, offset=pc, endian=endian,
            member_sha256=hashlib.sha256(program).hexdigest(), opcode=word, frame=field,
            ordinal=ordinal, tick=tick)
    a.output.write_text(json.dumps(result, indent=2) + "\n")
