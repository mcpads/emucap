"""Compare guest-executed ARM/Thumb opcodes to the last DMA beat for each byte."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from dma_fixture import channels, native_fixture
from dma_recording import BEAT, CLASSES, CPU, FENCE
from processor_clock import ROOT, Witness, cartridge, free_port


def program(cpu, channel, width, src, dst, revisit=False):
    # Keep the real BIOS VBlank callback and both CPUs' existing IRQ return.
    original = native_fixture.interrupt_program(cpu)
    words = list(struct.unpack(f"<{len(original) // 4}I", original))
    ret = words.index(0xE12FFF1E)
    words[ret] = 0xEA000000 | (len(words) - ret - 2)
    literals = []

    def load(reg, value):
        literals.append((len(words), value))
        words.append(0xE59F0000 | reg << 12)

    def dma(source, destination, unit, count):
        load(4, source)
        load(5, destination)
        load(6, 0x80000000 | ((unit == 4) << 26) | count)
        words.extend(
            [0xE5814000, 0xE5815004, 0xE5816008, 0xE5916008, 0xE3160102, 0x1AFFFFFC]
        )

    def execute(address, result_slot):
        load(4, address | cpu)
        # ADD r2,pc,#0; BX r4; STR r0,[r3,#slot]. Target returns via BX r2.
        words.extend([0xE28F2000, 0xE12FFF14, 0xE5830000 | result_slot])

    opcode = 0x2007 if cpu else 0xE3A00007  # MOV[S] r0,#7
    pair = 0x47102007 if cpu else opcode  # Thumb BX r2
    load(1, 0x040000B0 + 12 * channel)
    load(3, dst + 0x80)
    if revisit:
        # Previous IRQ completed. Run its CPU-modified instruction before this field's DMA.
        words.extend([0xE593400C, 0xE354000B])  # LDR r4,[r3,#12]; CMP r4,#11
        skip = len(words)
        words.append(0)
        execute(dst, 16)
        words[skip] = 0x1A000000 | (len(words) - skip - 2)  # BNE
    load(4, src)
    load(5, pair)
    words.append(0xE5845000)
    load(5, 0xE12FFF12)  # ARM BX r2
    words.append(0xE5845004)
    dma(src, dst, width, 2)
    execute(dst, 0)
    offset = 0 if cpu else 2
    # A separately addressed copy with the same bytes gives the second beat its own identity.
    load(4, src + 16)
    load(5, opcode if cpu else opcode >> 16)
    words.append(0xE1C450B0)
    dma(src + 16, dst + offset, 2, 1)
    execute(dst, 4)
    load(4, dst)
    words.extend([0xE3A05009, 0xE5C45000])  # STRB changes immediate 7 to 9
    execute(dst, 8)
    load(4, dst + 32)
    load(5, 0x4710200B if cpu else 0xE3A0000B)
    words.append(0xE5845000)
    if not cpu:
        load(5, 0xE12FFF12)
        words.append(0xE5845004)
    execute(dst + 32, 12)
    words.append(0xE12FFF1E)
    for i, value in literals:
        words[i] |= (len(words) - i - 2) * 4
        words.append(value)
    return struct.pack(f"<{len(words)}I", *words)


def reseal_closing_count(path, work):
    forged = work / "changed-count" / path.name
    shutil.copytree(path, forged)
    manifest_path = forged / "manifest.json"
    manifest = json.loads(manifest_path.read_bytes())
    changed = 0
    for member in manifest["members"]:
        if member["role"] != "events":
            continue
        segment = forged / member["path"]
        events = [json.loads(line) for line in segment.read_bytes().splitlines()]
        endings = [e for e in events if e["class"] == FENCE and e["payload"]["closing"]]
        if endings:
            assert len(endings) == 1
            endings[0]["payload"]["native_count"] += 1
            data = b"".join(
                json.dumps(e, separators=(",", ":")).encode() + b"\n" for e in events
            )
            segment.write_bytes(data)
            member.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
            changed += 1
    assert changed == 1
    data = json.dumps(manifest, separators=(",", ":")).encode()
    manifest_path.write_bytes(data)
    return forged, hashlib.sha256(data).hexdigest()


def archive_events(path):
    return [
        json.loads(line)
        for file in sorted((path / "events").glob("*.ndjson"))
        for line in file.read_bytes().splitlines()
    ]


def campaign_lookup(cli, work, refs):
    windows = [archive_events(Path(r["bundle_path"])) for r in refs]
    start = windows[0][0]["frame"]
    last = windows[-1][-1]["frame"]
    assert last == start + 1
    index = work / "campaign.jsonl"
    header = dict(origin="next_frame_boundary", f_start=start, f_end=last + 1)
    members = [{k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in refs]

    def write_index(selected):
        index.write_text("".join(json.dumps(x) + "\n" for x in [header, *selected]))

    write_index(members)
    result = {}
    for cpu, _, width, _, dst, _ in channels():
        rows = [e["payload"] for e in windows[-1] if
                e["class"] == CPU and e["frame"] == last and e["payload"]["cpu_id"] == cpu]
        hit = next(i for i, row in enumerate(rows) if row["pc"] == dst)
        assert rows[hit + 1]["r0"] == 9
        args = ["--address", str(dst), "--ordinal", str(rows[hit]["ordinal"])]
        command = [cli, "lookup-nds-dma-dispatch-campaign", index, *args]
        receipt = json.loads(subprocess.check_output(command))
        assert receipt["windows"] == len(refs)
        dispatch = receipt["dispatch"]
        assert dispatch["frame"] == last
        lanes = dispatch["bytes"]
        assert [b["matches"] for b in lanes] == [False] + [True] * (width - 1)
        assert all(b["latest_dma"]["frame"] == start for b in lanes)
        assert (lanes[0]["opcode_byte"], lanes[0]["dma_byte"]) == (9, 7)
        if len(refs) == 2:
            single = json.loads(subprocess.check_output([
                cli, "lookup-nds-dma-dispatch", refs[-1]["bundle_path"], "--manifest-sha256",
                refs[-1]["manifest_sha256"], *args]))
            assert all(b["latest_dma"] is None for b in single["dispatch"]["bytes"])
        result[("arm9", "arm7")[cpu]] = dispatch
    if len(refs) == 2:
        write_index(members[::-1])
        refused = subprocess.run(command, capture_output=True, text=True)
        assert refused.returncode and "campaign" in refused.stderr.lower(), refused.stderr
    return result


def run(cli, binaries, work, parts=None):
    cart = work / "dma.nds"
    cartridge(
        cart,
        [
            program(cpu, ch, width, src, dst, revisit=parts is not None)
            for cpu, ch, width, src, dst, _ in channels()
        ],
    )
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(work / "home"),
    )
    for key in ("EMUCAP_DESMUME_BIN", "EMUCAP_NDS_BRIDGE_BIN"):
        env.pop(key, None)
    w = Witness(work, env, binaries / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call(
            "launch",
            dict(system="nds", content_path=str(cart), display=False, sound=False),
        )
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
        w.call("step", dict(unit="frames", count=1))
        output = work / "archives"
        output.mkdir()
        def capture(frames):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=dict(origin="next_frame_boundary", frames=frames,
                                   event_classes=CLASSES, output_root=str(output)),
                ),
            )
            assert ref["integrity"] == "complete", ref
            return ref

        if parts is not None:
            return campaign_lookup(cli, work, [capture(frames) for frames in parts])
        ref = capture(1)
        path = Path(ref["bundle_path"])
        events = archive_events(path)
        rows = [e["payload"] for e in events if e["class"] == CPU]
        beats = [e["payload"] for e in events if e["class"] == BEAT]
        assert len(beats) == 6, beats

        def lookup(
            addr, ordinal, expect=None, bundle=path, digest=ref["manifest_sha256"]
        ):
            args = [
                cli,
                "lookup-nds-dma-dispatch",
                bundle,
                "--manifest-sha256",
                digest,
                "--address",
                str(addr),
                "--ordinal",
                str(ordinal),
            ]
            p = subprocess.run(args, capture_output=True, text=True)
            if expect:
                assert p.returncode and expect in p.stderr, p.stderr
                return
            assert p.returncode == 0, p.stderr
            return json.loads(p.stdout)["dispatch"]

        result = {}
        for cpu, ch, width, src, dst, _ in channels():
            memory = w.call(
                "read_memory",
                dict(memory_type=("arm9", "arm7")[cpu], address=dst + 128, length=16),
            )
            assert struct.unpack("<4I", bytes.fromhex(memory["hex"])) == (
                7,
                7,
                9,
                11,
            ), memory
            selected = [
                r for r in rows if r["cpu_id"] == cpu and r["pc"] in (dst, dst + 32)
            ]
            assert (
                len(selected) == 4 and [r["width"] for r in selected] == [width] * 4
            ), selected
            lane = [r for r in rows if r["cpu_id"] == cpu]
            for row, expected in zip(selected, (7, 7, 9, 11), strict=True):
                following = lane[lane.index(row) + 1]
                assert (
                    following["pc"] == row["pc"] + width and following["r0"] == expected
                ), following
                assert row["cpsr"] & 0x20 == (0x20 if cpu else 0), row
            transfers = [b for b in beats if b["cpu_id"] == cpu]
            assert [(b["source"], b["destination"], b["width"]) for b in transfers] == [
                (src, dst, width),
                (src + width, dst + width, width),
                (src + 16, dst + (0 if cpu else 2), 2),
            ], transfers
            cases = [lookup(r["pc"], r["ordinal"]) for r in selected]
            first, second, changed, no_dma = [c["bytes"] for c in cases]
            assert all(
                b["matches"]
                and b["latest_dma"]["source"] == src
                and b["latest_dma"]["width"] == width
                and b["latest_dma"]["cpu_id"] == cpu
                and b["latest_dma"]["channel"] == ch
                for b in first
            ), first
            offset = 0 if cpu else 2
            for i, b in enumerate(second):
                beat = b["latest_dma"]
                assert b["matches"]
                if offset <= i < offset + 2:
                    assert (
                        beat["source"] == src + 16
                        and beat["destination"] == dst + offset
                    )
                    assert (
                        beat["width"] == 2
                        and beat["sequence"] > first[i]["latest_dma"]["sequence"]
                    )
                else:
                    assert beat == first[i]["latest_dma"]
            assert [b["matches"] for b in changed] == [False] + [True] * (width - 1)
            assert changed[0]["dma_byte"] == 7 and changed[0]["opcode_byte"] == 9
            assert all(b["latest_dma"] is None and b["matches"] is None for b in no_dma)
            lookup(dst + 32, selected[0]["ordinal"], "different PC")
            lookup(dst, rows[-1]["ordinal"] + 1, "outside")
            lookup(dst + 1, selected[0]["ordinal"], "aligned")
            result[("arm9", "arm7")[cpu]] = dict(
                guest_words=[7, 7, 9, 11], dispatches=cases
            )
        forged, digest = reseal_closing_count(path, work)
        early = result["arm9"]["dispatches"][0]
        lookup(early["pc"], early["global_ordinal"], "DMA", forged, digest)
        return dict(
            server=status["server_build"],
            native=launch["binary"],
            manifest_sha256=ref["manifest_sha256"],
            cpu_instructions=len(rows),
            native_dma_beats=len(beats),
            rejected_resealed_closing_count=True,
            result=result,
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--campaign", action="store_true", help="Compare a split and an independent two-field recording")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="nds-dma-execute-") as tmp:
        root = Path(tmp)
        cli, binaries = args.cli.resolve(), args.bin.resolve()
        if args.campaign:
            results = []
            for label, parts in [("split", [1, 1]), ("whole", [2])]:
                work = root / label
                work.mkdir()
                results.append(run(cli, binaries, work, parts))
            assert results[0] == results[1]
            print(json.dumps(results[0]))
        else:
            print(json.dumps(run(cli, binaries, root)))
