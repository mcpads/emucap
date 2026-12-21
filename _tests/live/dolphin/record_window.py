#!/usr/bin/env python3
"""Qualify native GameCube/Wii VI-field instruction archives on executables and staged discs."""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

from instruction_breakpoints import ROOT, Witness, file_word, free_port
from dolphin_frame_restore import runtime_binary

BLOCK = "dolphin_ppc_instruction_block"
FENCE = "dolphin_ppc_instruction_fence"
CLASSES = ["frame_boundary", BLOCK, FENCE, "frame_completed"]
DOMAIN = "dolphin.ppc_core_timing"


def read(path):
    return json.loads(path.read_text())


def dump(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n")


def cli_json(cli, *args):
    return json.loads(subprocess.check_output([cli, *args]))


def verify_trace(cli, ref):
    return cli_json(
        cli,
        "verify-instruction-trace",
        ref["bundle_path"],
        "--manifest-sha256",
        ref["manifest_sha256"],
    )


def campaign(cli, output, refs):
    manifests = [read(Path(ref["bundle_path"]) / "manifest.json") for ref in refs]
    scope = dict(
        origin="next_frame_boundary",
        f_start=manifests[0]["scope"]["f_start"],
        f_end=manifests[-1]["scope"]["f_end"],
    )
    output.write_text(
        "".join(
            json.dumps(x) + "\n"
            for x in [scope]
            + [{k: ref[k] for k in ("bundle_path", "manifest_sha256")} for ref in refs]
        )
    )
    return cli_json(cli, "verify-instruction-campaign", output)


def uleb(data, pos):
    value = 0
    for shift in range(0, 64, 7):
        byte = data[pos]
        pos += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, pos
    raise ValueError("oversized EIB1 integer")


def ring_rows(block, cutoff):
    data, count, ordinal, tick = block
    cells = list(struct.unpack_from("<237I", data, 24))
    at = 24 + len(cells) * 4
    for n in range(count):
        if n:
            dt, at = uleb(data, at)
            changes, at = uleb(data, at)
            tick += dt
            index = 0
            for _ in range(changes):
                gap, at = uleb(data, at)
                delta, at = uleb(data, at)
                index += gap
                cells[index] ^= delta
                index += 1
        if ordinal + n >= cutoff:
            yield ordinal + n, tick, cells.copy()
    assert at == len(data)


def check_registers(c, row):
    regs = dict(row["registers"])

    def match(key, expected):
        value = regs.pop("cpu." + key)
        assert value == expected, (key, value, expected)

    assert [row["pc"], row["opcode"], row["physical_address"]] == c[:3]
    assert {"real": 0, "bat": 1, "page_table": 2, "page": 2}[row["mapping"]] == c[3]
    match("pc", c[0])
    for i, name in enumerate(
        ("msr", "cr", "xer", "lr", "ctr", "fpscr", "srr0", "srr1"), 4
    ):
        match(name, c[i])
    for i in range(32):
        match(f"r{i}", c[12 + i])
        for pair in range(2):
            offset = 44 + 4 * i + 2 * pair
            match(f"ps{pair}_{i}", f"{c[offset] | (c[offset+1] << 32):016x}")
    for i in range(8):
        match(f"gqr{i}", c[172 + i])
    for i in range(16):
        match(f"sr{i}", c[180 + i])
    assert not regs, regs


def gc_dol_word(disc, pc):
    # Offsets and virtual addresses are the big-endian entries in the GC disc
    # header and the boot DOL text table. Titles can also execute relocated RAM.
    with disc.open("rb") as f:
        f.seek(0x1C)
        if f.read(4) != bytes.fromhex("c2339f3d"):
            return None
        f.seek(0x420)
        base, = struct.unpack(">I", f.read(4))
        if not base:
            return None
        f.seek(base)
        hdr = f.read(256)
        if len(hdr) != 256:
            return None
        for index in range(7):
            def word(offset):
                return struct.unpack_from(">I", hdr, 4 * index + offset)[0]
            address, size = word(72), word(144)
            if address <= pc and pc + 4 <= address + size:
                offset = base + word(0) + pc - address
                f.seek(offset)
                data = f.read(4)
                if len(data) == 4:
                    return offset, int.from_bytes(data, "big")
    return None


def digest_file(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def inspect(cli, ref, ring, content, disc=False):
    proof = verify_trace(cli, ref)
    assert proof["producer_coverage"]["status"] == "native_ordinals", proof
    root = Path(ref["bundle_path"])
    manifest = read(root / "manifest.json")
    assert manifest["loss"]["dropped"] == 0 and not manifest["loss"]["truncated"]
    frame_hashes = {}
    retained = deque()
    retained_count = count = num_blocks = 0
    fences, boundaries, completed = [], [], []
    for part in sorted((root / "events").glob("*.ndjson")):
        with part.open() as f:
            for line in f:
                row = json.loads(line)
                p, frame = row["payload"], row["frame"]
                if row["class"] == "frame_boundary":
                    boundaries.append(frame)
                    frame_hashes[frame] = hashlib.sha256()
                elif row["class"] == "frame_completed":
                    completed.append(frame)
                elif row["class"] == FENCE:
                    assert row["clock"]["domain"] == DOMAIN
                    fences.append(dict(**p, tick=row["clock"]["tick"], frame=frame))
                else:
                    assert row["class"] == BLOCK and row["clock"]["domain"] == DOMAIN
                    data = bytes.fromhex(p["block_hex"])
                    magic, width, n, ordinal, tick = struct.unpack_from("<4sHHQQ", data)
                    assert (magic, width, n, ordinal, tick) == (
                        b"EIB1",
                        237,
                        p["rows"],
                        p["ordinal"],
                        row["clock"]["tick"],
                    )
                    assert p["epoch"] == fences[0]["epoch"]
                    # Include actual clock and every register delta. Ordinal labels restart on load.
                    frame_hashes[frame].update(
                        struct.pack("<I", len(data)) + data[:8] + data[16:]
                    )
                    count += n
                    num_blocks += 1
                    retained.append((data, n, ordinal, tick))
                    retained_count += n
                    while retained_count - retained[0][1] >= 32:
                        retained_count -= retained.popleft()[1]
    start, end = manifest["scope"]["f_start"], manifest["scope"]["f_end"]
    assert boundaries == completed == list(range(start, end))
    assert [x["closing"] for x in fences] == [False, True]
    a, b = fences
    assert (b["frame"], a["frame"], b["ordinal"] - a["ordinal"]) == (
        end - 1,
        start,
        count,
    )
    assert count > 32 and num_blocks > 1
    assert (
        ring["next_dispatch_ordinal"] == b["ordinal"]
        and ring["clock_epoch"] == b["epoch"]
    )
    decoded = [r for blk in retained for r in ring_rows(blk, b["ordinal"] - 32)]
    assert len(decoded) == len(ring["trace"]) == 32
    words, disc_offsets = {}, {}
    for (ordinal, tick, cells), observed in zip(decoded, ring["trace"], strict=True):
        assert (ordinal, tick) == (observed["ordinal"], observed["clock"]["value"])
        assert observed["clock"]["domain"] == DOMAIN
        check_registers(cells, observed)
        pc = cells[0]
        if disc:
            if pc not in words and (entry := gc_dol_word(content, pc)) and entry[1] == cells[1]:
                disc_offsets[pc], words[pc] = entry
        else:
            if pc not in words:
                words[pc] = file_word(content, pc)
            assert cells[1] == words[pc], (pc, cells[1], words[pc])
    return dict(
        frames=[start, end],
        instructions=count,
        blocks=num_blocks,
        fences=fences,
        ring_samples=len(decoded),
        source_opcodes=words,
        disc_offsets=disc_offsets,
        manifest_sha256=ref["manifest_sha256"],
        field_projection=[v.hexdigest() for v in frame_hashes.values()],
    )


def staged_identity(session, content):
    binary = runtime_binary(session)
    actual = binary.parent / "Sys"
    all_assets = hashlib.sha256()
    firmware = hashlib.sha256()
    for p in sorted(
        actual.rglob("*"), key=lambda path: path.relative_to(actual).as_posix()
    ):
        if p.is_file():
            name = p.relative_to(actual).as_posix()
            line = (
                hashlib.sha256(p.read_bytes()).hexdigest() + "  " + name + "\n"
            ).encode()
            all_assets.update(line)
            if name.startswith(("GC/", "Wii/")):
                firmware.update(line)
    original = digest_file(content)
    media = binary.parent.parent / "recording-media" / content.name
    assert digest_file(media) == original
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    assert digest == hashlib.sha256(Path(session["binary"]).read_bytes()).hexdigest()
    return {
        "emulator_build": digest,
        "firmware_manifest_sha256": firmware.hexdigest(),
        "runtime_components_sha256": all_assets.hexdigest(),
        "content_sha256": original,
    }


def run(args):
    output = args.output.resolve()
    output.mkdir(parents=True)
    content = args.content.resolve(strict=True)
    cli = args.bin.resolve() / "emucap"
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(args.repo.resolve()),
        EMUCAP_EMU_HOME=str(output / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    env.pop("EMUCAP_DOLPHIN_CONFIG_DIR", None)
    env.pop("EMUCAP_DOLPHIN_RECORDING", None)
    if args.native:
        env["EMUCAP_DOLPHIN_HEADLESS_BIN"] = str(args.native.resolve(strict=True))
    w = Witness(output, env, args.bin.resolve() / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        session = w.call(
            "launch",
            dict(
                system=args.system,
                content_path=str(content),
                execution_profile="instruction_recording",
                sound=False,
                display=False,
            ),
        )
        w.call("pause")
        status = w.call("status")
        dump(output / "status.json", status)
        assert status["contracts"]["state"] == "validated", status["contracts"]
        assert set(CLASSES) <= {
            c["id"] for c in status["recording_capability"]["event_classes"]
        }
        assert status["processor_clock_capability"]["engine"] == "Interpreter64"

        def debug(op, **kw):
            return w.call(
                "debug",
                dict(operation=op, arguments=kw, known_capability_revision=revision),
            )

        def capture(n, limit=None):
            limits = {"max_host_ms": 120000}
            if limit is not None:
                limits["max_events"] = limit
            return debug(
                "record_window",
                frames=n,
                origin="next_frame_boundary",
                event_classes=CLASSES,
                output_root=str(bundles),
                limits=limits,
            )

        bundles = output / "bundles"
        bundles.mkdir()
        w.speed({"mode": "unlimited"})
        w.call("step", {"unit": "frames", "count": args.warmup})
        if args.disc:
            revision = w.call("debug", {"operation": "describe"})["capability_revision"]
            debug("set_trace", enabled=True)
            ref = capture(1)
            observed = inspect(cli, ref, debug("get_trace", count=32), content, disc=True)
            proof = campaign(cli, output / "scope.jsonl", [ref])
            identity = staged_identity(session, content)
            assert proof["runtime"]["content"]["sha256"] == identity["content_sha256"]
            for key in ("emulator_build", "firmware_manifest_sha256", "runtime_components_sha256"):
                assert proof["runtime"][key] == identity[key]
            dump(output / "result.json", dict(proof=proof, window=observed))
            return
        state = {"path": str(output / "start.state")}
        w.call("save_state", state)
        identity = staged_identity(session, content)
        runs = []
        for name, partition in [("split", [1, 1]), ("whole", [2])]:
            w.call("load_state", state)
            revision = w.call("debug", {"operation": "describe"})["capability_revision"]
            debug("set_trace", enabled=True)
            refs, snapshots = [], []
            for n in partition:
                ref = capture(n)
                refs.append(ref)
                ring = debug("get_trace", count=32)
                snapshots.append(inspect(cli, ref, ring, content))
            debug("set_trace", enabled=False)
            proof = campaign(cli, output / f"{name}.jsonl", refs)
            assert proof["runtime"]["content"]["sha256"] == identity["content_sha256"]
            for key in (
                "emulator_build",
                "firmware_manifest_sha256",
                "runtime_components_sha256",
            ):
                assert proof["runtime"][key] == identity[key], key
            result = dict(proof=proof, windows=snapshots)
            dump(output / f"{name}.json", result)
            runs.append(result)

        split, whole = runs
        first, second = split["windows"]
        assert first["fences"][1]["ordinal"] == second["fences"][0]["ordinal"]
        assert first["fences"][1]["tick"] == second["fences"][0]["tick"]
        a, b = split["proof"], whole["proof"]
        assert a["runtime"] == b["runtime"] and a["clock_epoch"] != b["clock_epoch"]
        for key in ("instruction_records", "f_start", "f_end"):
            assert a[key] == b[key], key
        for key in ("start", "end"):
            assert a[key]["tick"] == b[key]["tick"], key
        assert (
            first["field_projection"] + second["field_projection"]
            == whole["windows"][0]["field_projection"]
        )
        limited = capture(1, 4)
        path = Path(limited["bundle_path"])
        manifest = read(path / "manifest.json")
        loss = manifest["loss"]
        assert loss["truncated"] and loss["dropped"] > 0
        assert (
            manifest["cleanup"]["hooks"] == "released"
            and manifest["cleanup"]["sink"] == "released"
        )
        rejected = subprocess.run(
            [
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                limited["manifest_sha256"],
            ],
            capture_output=True,
            text=True,
        )
        assert rejected.returncode != 0
        dump(
            output / "result.json",
            dict(
                system=args.system,
                content_sha256=digest_file(content),
                runs=runs,
                loss=loss,
                strict_rejection=rejected.stderr,
                binary=session["binary"],
            ),
        )
    finally:
        try:
            if session:
                w.call("stop", {"launch_id": session["launch_id"]})
        finally:
            w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--system", choices=["gamecube", "wii"], required=True)
    parser.add_argument("--content", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--disc", action="store_true", help="verify one native field on a single-file disc")
    parser.add_argument("--warmup", type=int, default=120)
    run(parser.parse_args())
