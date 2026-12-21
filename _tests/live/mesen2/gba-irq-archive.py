"""Record GBA IRQ frame windows and compare the native events with actual ARM CPU dispatches."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

guest = importlib.import_module("gba-irq-boundaries")
write_index = importlib.import_module("snes-poll-campaign").write_index
BLOCK = "gba_arm7tdmi_irq_block"
FENCE = "gba_arm7tdmi_irq_fence"
CLASSES = [*guest.CLASSES, BLOCK, FENCE]
ROW = struct.Struct("<QQQQ8IB")


def fixture(out, kind):
    bios, rom, ret = guest.firmware_and_rom(
        out,
        kind not in ("masked", "idle"),
        True,
        kind.endswith("ldm"),
        kind.startswith("thumb"),
    )
    if kind.endswith("empty-ldm"):
        # LDMIA r12!,{}^ has no explicit PC bit. Check the actual stored PC and 16-register writeback.
        data = bytearray(rom.read_bytes())
        assert struct.unpack_from("<I", data, ret - guest.BASE) == (0xE8DC8000,)
        struct.pack_into("<I", data, ret - guest.BASE, 0xE8FC0000)
        rom.write_bytes(data)
    if kind == "idle":
        # Disable all IE bits. The BIOS HALT then spans complete empty native frames.
        data = bytearray(rom.read_bytes())
        struct.pack_into("<I", data, 0xC0 + 6 * 4, 0xE3A02000)
        rom.write_bytes(data)
    if kind == "timer":
        # Timer 0 overflow every 4096 master ticks. Use HALT between services.
        data = bytearray(rom.read_bytes())
        struct.pack_into("<I", data, 0xC0 + 6 * 4, 0xE3A02008)
        struct.pack_into("<I", data, 0, 0xEA00007E)
        struct.pack_into(
            "<6I",
            data,
            0x200,
            0xE3A00301,
            0xE2800C01,
            0xE59F1004,
            0xE5801000,
            0xEAFFFFAA,
            0x00C0F000,
        )
        rom.write_bytes(data)
    return bios, rom, ret


def events(ref):
    return [
        json.loads(line)
        for f in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson"))
        for line in f.read_bytes().splitlines()
    ]


def decode(ref, ret, enabled):
    rows = events(ref)
    cpu = [r for r in rows if r["class"] == guest.CPU]
    native = []
    for f in sorted({r["frame"] for r in rows}):
        frame = [r for r in rows if r["frame"] == f]
        lo, hi = [r["payload"] for r in frame if r["class"] == FENCE]
        assert not lo["closing"] and hi["closing"] and lo["epoch"] == hi["epoch"]
        data = b"".join(
            bytes.fromhex(r["payload"]["data"]) for r in frame if r["class"] == BLOCK
        )
        cs = [r for r in frame if r["class"] == guest.CPU]
        assert lo["rows_sha256"] == hashlib.sha256(b"").hexdigest()
        assert hashlib.sha256(data).hexdigest() == hi["rows_sha256"]
        assert hi["fetches"] - lo["fetches"] == len(cs)
        owned = {lo["fetches"] + i: r for i, r in enumerate(cs)}
        decoded = list(ROW.iter_unpack(data))
        assert [r[0] for r in decoded] == list(range(lo["count"], hi["count"]))
        for (
            sequence,
            tick,
            complete,
            ordinal,
            pc,
            interrupted,
            dest,
            opcode,
            before,
            after,
            spsr,
            lr,
            kind,
        ) in decoded:
            owner = owned[ordinal if kind else ordinal - 1]
            target = owned[ordinal + 1 if kind else ordinal]
            assert owner["payload"]["pc"] == pc and owner["payload"]["opcode"] == opcode
            assert (
                target["payload"]["pc"] == dest
                and target["clock"]["tick"] >= complete >= tick
            )
            if kind == 0:
                assert (
                    dest == 0x18
                    and before == spsr
                    and target["payload"]["r14_irq"] == lr
                    and target["payload"]["cpsr"] == after
                )
            else:
                assert (
                    pc == ret
                    and interrupted == 0
                    and after == spsr
                    and owner["payload"]["cpsr"] == before
                )
        native.extend(decoded)
    assert not native or enabled
    return len(cpu), native


def launch(args, name, parts, kind):
    out = args.output / name
    out.mkdir()
    bios, rom, ret = fixture(out, kind)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_GBA_BIOS=str(bios),
    )
    if args.native:
        env["MESEN_BIN"] = str(args.native.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(out, env, args.bin / "emucap-mcp")
    handle = None
    try:
        w.process.initialize()
        handle = w.call(
            "launch",
            dict(
                system="gba",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        st = w.call("status")
        assert set(CLASSES) <= {
            c["id"] for c in st["recording_capability"]["event_classes"]
        }

        def debug(name, **p):
            return w.call(
                "debug",
                dict(
                    operation=name,
                    known_capability_revision=st["capability_revision"],
                    arguments=p,
                ),
            )

        def record(origin, n, **opt):
            return debug(
                "record_window",
                origin=origin,
                frames=n,
                event_classes=CLASSES,
                output_root=str(out),
                **opt
            )

        refs = []
        intervals = []
        all_rows = []
        for i, n in enumerate(parts):
            origin = "next_frame_boundary" if i else "launch_first_instruction"
            ref = record(origin, n)
            assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
            count, rows = decode(ref, ret, kind not in ("masked", "idle"))
            f_start = sum(parts[:i])
            refs.append(dict(ref, origin=origin, f_start=f_start, f_end=f_start + n))
            intervals.append(dict(cpu=count, irq=len(rows)))
            all_rows.extend(rows)
        index = write_index(out / "campaign.jsonl", refs)
        if kind in ("masked", "idle"):
            assert not all_rows
            if kind == "idle":
                assert intervals[-1] == dict(cpu=0, irq=0)
        else:
            assert len(all_rows) >= 2 and [r[-1] for r in all_rows] == [0, 1] * (
                len(all_rows) // 2
            )
        history = debug("read_irq_transitions", limit=32)
        if kind == "timer":
            assert len(all_rows) > 64 and history["evicted_count"] == len(all_rows) - 64
        assert history["end_sequence"] == len(all_rows)
        for event in history["entries"]:
            row = all_rows[event["sequence"]]
            assert (row[1], row[2], row[4], row[6], row[7]) == (
                event["clock"]["tick"],
                event["completion_tick"],
                event["pc"],
                event["destination_pc"],
                event["opcode"],
            )
        ram = struct.unpack(
            "<6I",
            bytes.fromhex(
                w.call(
                    "read_memory",
                    dict(memory_type="gbaMemory", address=guest.RAM, length=24),
                )["hex"]
            ),
        )
        assert ram[0] == len(all_rows) // 2
        if all_rows:
            assert (
                ram[1] == all_rows[-1][10]
                and ram[2] == all_rows[-1][11]
                and ram[3] & (8 if kind == "timer" else 1)
            )
        elif kind == "masked":
            assert ram[4] & 1
        if kind.startswith("thumb"):
            assert all_rows[0][4:8] == (0x64, 0x08000246, 0x18, 0x4770)
            assert (
                all_rows[0][8] & 0x20
                and all_rows[1][6] == 0x08000246
                and all_rows[1][9] & 0x20
            )
        extra = {}
        if kind.endswith("empty-ldm"):
            entry, returned = all_rows
            dispatches = [r["payload"] for ref in refs for r in events(ref) if r["class"] == guest.CPU]
            owner, successor = dispatches[returned[3] : returned[3] + 2]
            pointer = owner["r12"]
            assert pointer == guest.RAM + 24
            observed = w.call(
                "read_memory", dict(memory_type="gbaMemory", address=pointer, length=4)
            )
            word = int.from_bytes(bytes.fromhex(observed["hex"]), "little")
            assert returned[7] == owner["opcode"] == 0xE8FC0000
            assert word == successor["pc"] == returned[6] == entry[5]
            assert successor["r12"] == pointer + 64
            assert returned[8] == owner["cpsr"] and owner["cpsr"] & 0x3f == 0x12
            assert ram[1] == successor["cpsr"] == owner["spsr_irq"] == returned[9]
            extra["empty_ldm"] = dict(
                opcode=owner["opcode"],
                owner=returned[3],
                base=pointer,
                base_after=successor["r12"],
                memory_word=word,
                pc=successor["pc"],
                cpsr_before=owner["cpsr"],
                cpsr_after=successor["cpsr"],
                spsr_irq=owner["spsr_irq"],
            )
        limit = record("next_frame_boundary", 2, limits=dict(max_events=10))
        assert (limit["integrity"] == "complete") == (kind == "idle")
        return dict(
            **extra,
            campaign=str(index),
            intervals=intervals,
            retained=history["end_sequence"] - history["first_retained"],
            evicted=history["evicted_count"],
            ram=list(ram),
            loss=limit["integrity"],
            partial=limit["bundle_path"],
            partial_sha=limit["manifest_sha256"],
            native_digest=hashlib.sha256(
                b"".join(ROW.pack(*r) for r in all_rows)
            ).hexdigest(),
        )
    finally:
        try:
            if handle:
                w.call("stop", dict(launch_id=handle["launch_id"]))
        finally:
            w.process.close()


def native_restore_probe(out):
    # Reuse the stopped LDM session's isolated application and generated BIOS.
    binaries = [
        p
        for p in (out / "home").rglob("Mesen.exe" if os.name == "nt" else "Mesen")
        if p.is_file() and (p.parent / "settings.json").is_file()
    ]
    assert len(binaries) == 1, binaries
    result = out / "native-restore.txt"
    with (out / "native-restore.log").open("w") as log:
        subprocess.run(
            [
                binaries[0],
                "--testRunner",
                "--timeout=30",
                "--donotSaveSettings",
                "--debug.scriptWindow.allowIoOsAccess=true",
                Path(__file__).with_suffix(".lua"),
                out / "vblank.gba",
            ],
            env=dict(os.environ, EMUCAP_GBA_IRQ_PROOF=str(result)),
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=55,
            check=True,
        )
    first, second, third, events, limited, full = map(int, result.read_text().split())
    assert first < second < third and (events, limited, full) == (2, 65, 130)
    return {
        "epochs": [first, second, third],
        "native_events": events,
        "limited_bytes": limited,
        "full_bytes": full,
    }


def verify(root, cli):
    results = json.loads((root / "result.json").read_text())
    for r in results.values():
        campaign = json.loads(
            subprocess.check_output([cli, "verify-instruction-campaign", r["campaign"]])
        )
        count = sum(i["irq"] for i in r["intervals"])
        assert (
            campaign["gba_irq"]["accepted"]
            == campaign["gba_irq"]["returned"]
            == count // 2
        )
        for ref in Path(r["campaign"]).read_text().splitlines()[1:]:
            ref = json.loads(ref)
            window = json.loads(
                subprocess.check_output(
                    [
                        cli,
                        "verify-instruction-trace",
                        ref["bundle_path"],
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ]
                )
            )
            assert (
                window["gba_irq"]["accepted"] + window["gba_irq"]["returned"]
                == window["gba_irq"]["closing"]["count"]
                - window["gba_irq"]["opening"]["count"]
            )
        check = subprocess.run(
            [
                cli,
                "verify-instruction-trace",
                r["partial"],
                "--manifest-sha256",
                r["partial_sha"],
            ],
            capture_output=True,
        )
        assert (check.returncode == 0) == (r["loss"] == "complete"), check.stderr
    if not {"timer-whole", "timer-split"} <= results.keys():
        return
    subprocess.run(
        [
            cli,
            "compare-instruction-campaigns",
            results["timer-whole"]["campaign"],
            results["timer-split"]["campaign"],
        ],
        check=True,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--native", type=Path)
    p.add_argument("--verify-existing", action="store_true")
    p.add_argument(
        "--case",
        action="append",
        choices=[
            "timer-split",
            "timer-whole",
            "ldm-whole",
            "empty-ldm-whole",
            "thumb-empty-ldm-whole",
            "masked-whole",
            "thumb-ldm-whole",
            "thumb-subs-whole",
            "idle-split",
        ],
    )
    a = p.parse_args()
    a.output = a.output.resolve()
    a.bin = a.bin.resolve()
    if a.verify_existing:
        verify(a.output, a.bin / "emucap")
    else:
        a.output.mkdir(parents=True)
        res = {}
        for kind, parts in [
            ("masked", [2]),
            ("ldm", [2]),
            ("empty-ldm", [2]),
            ("thumb-empty-ldm", [2]),
            ("thumb-subs", [2]),
            ("thumb-ldm", [2]),
            ("idle", [1, 1]),
            ("timer", [2]),
            ("timer", [1, 1]),
        ]:
            name = kind + ("-split" if len(parts) > 1 else "-whole")
            if a.case and name not in a.case:
                continue
            res[name] = launch(a, name, parts, kind)
            if kind == "ldm":
                res[name]["restore"] = native_restore_probe(a.output / name)
        assert not {"timer-whole", "timer-split"} <= res.keys() or (
            res["timer-whole"]["native_digest"] == res["timer-split"]["native_digest"]
        )
        (a.output / "result.json").write_text(json.dumps(res, indent=2) + "\n")
