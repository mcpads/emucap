#!/usr/bin/env python3
"""Record bounded SNES PPU data paths and compare actual renderer callbacks."""

import argparse
from collections import Counter
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import tempfile

from recording_archive import digest, archive_round_trip
import snes_ppu_fields as field_profile
from support import McpProcess, ROOT, campaign_member_path

BLOCK = "snes_ppu_lineage_block"
CPU_BLOCK = "snes_ppu_lineage_cpu_block"
STACK_BLOCK = "snes_ppu_lineage_stack_block"
INDEX_BLOCK = "snes_ppu_lineage_index_block"
IMMEDIATE_BLOCK = "snes_ppu_lineage_immediate_block"
SRAM_BLOCK = "snes_ppu_lineage_sram_block"
SRAM_FENCE = "snes_ppu_lineage_sram_fence"
ALU_BLOCK = "snes_ppu_lineage_alu_block"
ALU_FENCE = "snes_ppu_lineage_alu_fence"
INDEXED_ALU_BLOCK = "snes_ppu_lineage_indexed_alu_block"
POWER_BLOCK = "snes_ppu_lineage_power_block"
POWER_FENCE = "snes_ppu_lineage_power_fence"
PIXEL_BLOCK = "snes_ppu_lineage_pixel_block"
PIXEL_FENCE = "snes_ppu_lineage_pixel_fence"
OUTPUT_BLOCK = "snes_ppu_output_block"
DISPLAY_BLOCK = "snes_ppu_lineage_display_block"
DISPLAY_FENCE = "snes_ppu_lineage_display_fence"
WRITERS = (DISPLAY_BLOCK, field_profile.BLOCK)
OUTPUTS = {
    PIXEL_BLOCK: OUTPUT_BLOCK,
    DISPLAY_BLOCK: "snes_ppu_display_output_block",
    field_profile.BLOCK: field_profile.OUTPUT,
}
SEEDED = (POWER_BLOCK, *OUTPUTS)
ARITHMETIC_BLOCKS = (ALU_BLOCK, INDEXED_ALU_BLOCK, *SEEDED)
FENCES = {
    SRAM_BLOCK: SRAM_FENCE,
    ALU_BLOCK: ALU_FENCE,
    INDEXED_ALU_BLOCK: ALU_FENCE,
    POWER_BLOCK: POWER_FENCE,
    PIXEL_BLOCK: PIXEL_FENCE,
    DISPLAY_BLOCK: DISPLAY_FENCE,
    field_profile.BLOCK: field_profile.FENCE,
}
SAVE_BLOCKS = (SRAM_BLOCK, *ARITHMETIC_BLOCKS)
BLOCKS = (BLOCK, CPU_BLOCK, STACK_BLOCK, INDEX_BLOCK, IMMEDIATE_BLOCK, *SAVE_BLOCKS)
FENCE = "snes_ppu_lineage_fence"
OBJ = "snes_ppu_obj_consumption_read"
BG = "snes_ppu_bg_chr_fetch"
CG = "snes_ppu_cgram_lookup"
ROW = struct.Struct("<QQIIIHBB")
TILE = bytes(((n * 29 + 37) & 255 for n in range(32)))


def write_json(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n")


def fixture(
    path,
    clobber=False,
    mode=0,
    bridge=None,
    *,
    hdma=False,
    palette_copy=None,
    sram_ports=None,
    power_on=False,
    startup=None,
    last_word=None,
    display=None,
    midline=False,
    after_blank=None,
):
    """Copy a known word through ROM DMA, WMDATA, an alias, MVN and VRAM DMA."""
    rom = bytearray(32768)
    code = bytearray([0x78, 0x18, 0xFB, 0xE2, 0x30])  # SEI, CLC, XCE, SEP

    def write(addr, value):
        code.extend((0xA9, value, 0x8D, addr & 255, addr >> 8))

    def transfer(port, mode, source, length):
        for i, v in enumerate(
            (mode, port & 255, source & 255, source >> 8 & 255, source >> 16, length & 255, length >> 8)
        ):
            write(0x4300 + i, v)
        write(0x420B, 1)

    if startup:
        # Identical programs except for one STA destination. VMADDL updates
        # only the address. VMDATAL rewrites byte $100 before reset release.
        port, value = startup
        for reg, data in ((0x2100, 0x8F), (0x2115, 0x80), (0x2116, 0x80), (0x2117, 0), (port, value)):
            write(reg, data)
    if power_on:
        # Reset can finish a startup frame before the first fence. Defer
        # the transfers until the second measured frame.
        code.extend((0xC2, 0x10, 0xA2, 0, 0x32, 0xCA, 0xD0, 0xFD, 0xE2, 0x10))  # LDX, DEX/BNE
    write(0x2100, 0x8F)
    for i, v in enumerate((0, 0x10, 0)):
        write(0x2181 + i, v)
    transfer(0x2180, 0, 0x008400, len(TILE))
    if bridge == "stz":
        # A wide STZ clears both bytes. Rewrite only the high byte with STX,
        # then transfer them together as the Mode 7 map and tile-zero pixel.
        code.extend((0xA2, 0, 0xC2, 0x20, 0x9E, 0, 0x10, 0xE2, 0x20, 0x8E, 1, 0x10))
    elif bridge in ("stack", "rewrite"):
        # Force native SP=$1fef. PHB pushes DBR, then PHA writes B to $1fee
        # and the loaded low byte to $1fed. Only the arithmetic profiles track XBA.
        code.extend((0xC2, 0x10, 0xA2, 0xEF, 0x1F, 0x9A, 0xE2, 0x10))  # REP, LDX, TXS, SEP
        code.extend((0xA9, TILE[1], 0xEB, 0xAD, 0x22, 0x84, 0xC2, 0x20, 0x8B, 0x48))
        if bridge == "rewrite":
            code.extend((0xA2, TILE[0], 0x8E, 0xED, 0x1F))  # LDX, same-value STX to low byte
        code.extend((0xA9, 0x73, 0xE4, 0x68, 0xAB, 0x8D, 0, 0x10, 0xE2, 0x20))  # LDA, PLA, PLB, STA
    elif bridge:
        # Seed B with an immediate. The later narrow load supplies only the
        # low byte. A separate path through XBA must account for B.
        code.extend((0xA9, TILE[1], 0xEB, 0xDA, 0xAD, 0x22, 0x84, 0xFA))  # XBA, PHX, LDA, PLX
        if bridge == "masked":
            code.extend((0x29, 0xFF))  # AND changes no bits but ends the copy path.
        code.extend((0xC2, 0x20, 0x8D, 0, 0x10, 0xE2, 0x20))
    else:
        # The replacement byte is identical. One guest uses an instruction operand.
        code.extend((0xA9, TILE[0]) if clobber else (0xAD, 0x22, 0x84))
        code.extend((0x8D, 0, 0x10))
    # REP, LDA, LDX, LDY, MVN $7e->$7f, restore data bank and 8-bit registers.
    code.extend(
        (0xC2, 0x30, 0xA9, 31, 0, 0xA2, 0, 0x10, 0xA0, 0, 0, 0x54, 0x7F, 0x7E, 0x4B, 0xAB, 0xE2, 0x30)
    )
    write(0x2115, 0x80)
    write(0x2116, 0)
    write(0x2117, 0)
    transfer(0x2118, 1, 0x7F0000, len(TILE))
    # A 16-bit LDA and STA to the low WRAM mirror, then a CGDATA pair.
    palette_source = 0x7E1200
    use_sram = palette_copy and palette_copy.startswith("sram-")
    if use_sram:
        from snes_ppu_sram import emit_palette

        palette_source = emit_palette(palette_copy, code, write, transfer, sram_ports)
    elif palette_copy and palette_copy.startswith("arithmetic"):
        from snes_ppu_alu import emit_palette

        emit_palette(code, palette_copy)
    elif palette_copy in ("wram", "wram-rewrite"):
        # Copy LDA #$9625, STA $1200, RTL to $7e:1400. The operand fetches
        # now see WRAM. Only the original DMA read can establish a PRG root.
        routine = bytes((0xA9, 0x25, 0x96, 0x8D, 0, 0x12, 0x6B))
        rom[0x440 : 0x440 + len(routine)] = routine
        for i, v in enumerate((0, 0x14, 0)):
            write(0x2181 + i, v)
        transfer(0x2180, 0, 0x008440, len(routine))
        if palette_copy == "wram-rewrite":
            code.extend((0xA2, 0x25, 0x8E, 1, 0x14))  # same byte through an STX alias
        code.extend((0xC2, 0x20, 0x22, 0, 0x14, 0x7E, 0xE2, 0x20))  # REP, JSL, SEP
    elif palette_copy:
        # X and Y start at zero. PHB supplies PLB without changing the
        # data bank. The index operations leave both bytes in A intact.
        code.extend((0xA2, 0, 0xA0, 0, 0x8B, 0xC2, 0x20))
        code.extend((0xA9, 0x25, 0x96) if palette_copy.startswith("immediate") else (0xB9, 0x20, 0x84))
        code.extend((0xC8, 0xC8, 0x88, 0xE8, 0xCA))  # INY, INY, DEY, INX, DEX
        if palette_copy.endswith("masked"):
            code.extend((0x29, 0xFF, 0xFF))  # AND keeps the value, breaks the copy.
        code.extend((0xAB, 0x9D, 0, 0x12, 0xE2, 0x20))
    else:
        code.extend((0xC2, 0x20, 0xAD, 0x20, 0x84, 0x8D, 0, 0x12, 0xE2, 0x20))
    write(0x2121, 0)
    if hdma:
        # Two identical colors at different PRG offsets. On consecutive lines
        # channel 0 selects CGADD 0 and channel 1 reads the next WRAM pair.
        rom[0x424:0x426] = bytes((0x25, 0x96))
        code.extend((0xC2, 0x20, 0xAD, 0x24, 0x84, 0x8D, 2, 0x12, 0xE2, 0x20))
        rom[0x430:0x438] = bytes((0x82, 0, 0, 0, 0x82, 0, 0x12, 0))
        for channel, config in enumerate(((0, 0x21, 0x30, 0x84, 0), (0x42, 0x22, 0x34, 0x84, 0))):
            for reg, value in enumerate(config):
                write(0x4300 + 16 * channel + reg, value)
        write(0x4317, 0x7E)
        write(0x420C, 3)
    else:
        transfer(0x2122, 2, palette_source, 2)
    if mode:
        # Mode 7 samples map byte 0 and the high byte at the selected tile's pixel 0.
        # Mode 2 fetches its horizontal and vertical offsets one row apart in BG3.
        word = TILE[0] * 64 if mode == 7 else 32
        write(0x2116, word & 255)
        write(0x2117, word >> 8)
        transfer(0x2118, 1, 0x7F0000, 2)
        write(0x2105, mode)
        write(0x2109, 0)
        write(0x211A, 0)
        write(0x2133, 0)
        for reg in (0x210D, 0x210E, 0x2111, 0x2112, *range(0x211B, 0x2121)):
            write(reg, 0)
            write(reg, 0)
    if last_word:
        # Mode 0 BG1, base $c000. Put tile $3ff at the start of every map row
        # so its eighth pixel row consumes the physical word at $fffe.
        assert not mode and power_on
        for reg, data in (
            (0x2105, 0),
            (0x2107, 0),
            (0x210B, 6),
            (0x210D, 0),
            (0x210D, 0),
            (0x210E, 0),
            (0x210E, 0),
            (0x2115, 0x81),
            (0x2116, 0),
            (0x2117, 0),
        ):
            write(reg, data)
        for _ in range(32):
            write(0x2118, 0xFF)
            write(0x2119, 3)
        for reg, data in (
            (0x2115, 0x80),
            (0x2116, 0xFF),
            (0x2117, 0x7F),
            last_word,
            (0x2116, 0),
            (0x2117, 0),
        ):
            write(reg, data)
    write(0x212C, 1 if mode or last_word else 0x10)
    brightness = display(rom, write, transfer) if display else 15
    if display and not midline:
        # Wait for vblank. Releasing forced blank halfway through a tile
        # fetch can leave a map latch from before the recording.
        code.extend((0x2C, 0x12, 0x42, 0x10, 0xFB))  # BIT HVBJOY, BPL
    write(0x2100, brightness)
    if after_blank:
        after_blank(code, write)
    code.extend((0x80, 0xFE))
    assert len(code) <= 0x400
    rom[: len(code)] = code
    rom[0x400:0x420] = TILE
    rom[0x420:0x423] = bytes((0x25, 0x96, TILE[0]))
    rom[0x7FC0:0x7FD5] = b"EMUCAP LINEAGE PROBE "
    rom[0x7FD5:0x7FDC] = bytes((0x20, 0, 5, 0, 1, 0x33, 0))
    if use_sram:
        rom[0x7FD6] = 1  # ROM + RAM, no battery file
        rom[0x7FD8] = 3  # 8 KiB physical save RAM
    rom[0x7FFC:0x7FFE] = b"\x00\x80"
    check = (sum(rom) + 510) & 65535
    rom[0x7FDC:0x7FE0] = struct.pack("<HH", check ^ 65535, check)
    assert len(rom) == 32768
    path.write_bytes(rom)


@contextmanager
def session(args, root, rom):
    root.mkdir(mode=0o700)
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = dict(
        os.environ, EMUCAP_PORT=str(port), EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_EMU_HOME=str(root / "home")
    )
    control = McpProcess(args.bin / "emucap-mcp", env, stderr_path=root / "control.log")
    try:
        control.initialize()
        boot = control.tool("bootstrap", {})
        plan = control.tool("launch_plan", dict(system="snes", content_path=str(rom)))
        assert plan["ready_to_launch"], plan
        display = getattr(args, "display", False)
        launch = control.tool(
            "launch",
            dict(
                system="snes",
                content_path=str(rom),
                name="snes-lineage",
                execution_profile="repeatable",
                start_frozen=True,
                display=display,
                sound=False,
            ),
            # Staging the isolated application can take longer than a regular
            # tool call. Keep the controller alive to collect the launch ID.
            timeout=300,
        )
        assert launch.get("launched"), launch
        try:
            status = control.tool("status", {})
            assert (
                status["state"] == "frozen" and status["runtime_instance"]["launch_id"] == launch["launch_id"]
            )
            assert launch["display"] is display
            assert status["launch_start"]["headless"] is (not display)
            build = boot["server_build"]
            assert build == status["server_build"] == status["emulator_build"]
            assert not build.endswith("-dirty")
            if args.expected_build:
                assert build == args.expected_build
            yield control, status
        finally:
            stopped = control.tool("stop", dict(launch_id=launch["launch_id"]))
            write_json(root / "stop.json", stopped)
            assert stopped["launch_id"] == launch["launch_id"] and stopped["stopped"]
            assert stopped["runtime_instance"]["process_state"] == "exited"
    finally:
        control.close()


def record_window(
    control,
    status,
    root,
    rom,
    frames,
    movie,
    *,
    block,
    semantic=False,
    continuation=False,
    transfer_start=None,
    transfer_ports=False,
    counter=False,
    observations=None,
):
    build = status["server_build"]
    cap = status["recording_capability"]
    classes = [
        "frame_boundary",
        *(
            [OBJ, CG, BG]
            if semantic
            else [
                block,
                FENCES.get(block, FENCE),
            ]
        ),
        "frame_completed",
    ]
    if not semantic and block in OUTPUTS:
        classes.insert(-1, OUTPUTS[block])
    warmup = frames - 1 if semantic else 0
    if counter:
        assert semantic and continuation and frames == 1 and transfer_start is None
        classes[1:1] = ["snes_cpu_dispatch", "snes_instruction_counter_fence", "snes_content_read"]
    if transfer_start is not None:
        assert semantic and not continuation and 1 <= transfer_start <= frames
        classes.insert(1, "snes_transfer_access")
        warmup = transfer_start - 1
    if transfer_ports:
        assert transfer_start is not None
        classes.insert(1, "snes_transfer_enable")
        classes.insert(3, "snes_device_port_write")
    if observations:
        assert block in WRITERS and continuation and not semantic and transfer_start is None
        classes[1:-1] = observations
    assert set(classes) <= {c["id"] for c in cap["event_classes"]}
    snapshots = [
        dict(label=x, memory_type=y, address=0, length=z)
        for x, y, z in (
            ("vram", "snesVideoRam", 65536),
            ("cgram", "snesCgRam", 512),
            ("wram", "snesWorkRam", 131072),
        )
    ]
    if block in WRITERS:
        snapshots.append(dict(label="oam", memory_type="snesSpriteRam", address=0, length=544))
    if block in SAVE_BLOCKS:
        regions = {r["memory_type"]: r["size"] for r in status["memory_regions"]}
        size = regions.get("snesSaveRam", 0)
        assert size == 0 or size in {1024 << i for i in range(1, 9)}
        for at in range(0, size, 131072):
            snapshots.append(
                {
                    "label": "sram" if not at else "sram-high",
                    "memory_type": "snesSaveRam",
                    "address": at,
                    "length": min(size - at, 131072),
                }
            )
    params = dict(
        origin="next_frame_boundary" if continuation else "reset_release",
        frames=frames - warmup,
        warmup_frames=warmup,
        require_repeatable=not continuation,
        terminal_snapshots=snapshots,
        terminal_state_profile="snes_ppu",
        limits=dict(max_host_ms=cap["limits"]["max_host_ms"]),
        event_classes=classes,
        output_root=str(root),
    )
    if movie is None:
        assert observations == ["snes_wram_bus_block", "snes_wram_writer_fence"]
    else:
        params["input_path"] = str(movie)
    write_json(
        root / "plan.json",
        dict(
            server_build=build,
            launch_id=status["runtime_instance"]["launch_id"],
            revision=cap["revision"],
            movie=digest(movie) if movie else None,
            media=digest(rom),
            request=params,
        ),
    )
    result = control.tool(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=params,
        ),
        timeout=300,
    )
    write_json(root / "record.json", result)
    assert result["integrity"] == "complete" and result["dropped"] == 0
    path = Path(result["bundle_path"])
    assert digest(path / "manifest.json") == result["manifest_sha256"]
    manifest = json.loads((path / "manifest.json").read_bytes())
    runtime = manifest["runtime"]
    assert runtime["server_build"] == runtime["adapter_build"] == build
    assert runtime["content"]["sha256"] == digest(rom)
    assert runtime["capability_revision"] == cap["revision"]
    if movie is None:
        assert not manifest["request"].get("input_movie")
    else:
        assert manifest["request"]["input_movie"]["sha256"] == digest(movie)
    assert runtime["execution_profile"]["id"] == "mesen_snes_repeatable"
    return path, manifest, result


def capture(args, root, rom, frames, movie, *, semantic=False, block=None):
    endpoint = None
    with session(args, root, rom) as (control, status):
        # Keep each input inside its own managed import root.
        local = root / "source.movie"
        shutil.copyfile(movie, local)
        captured = record_window(
            control,
            status,
            root,
            rom,
            frames,
            local,
            block=block or args.block,
            semantic=semantic,
        )
        if not semantic and (block or args.block) in OUTPUTS:
            from snes_ppu_pixels import screenshot, verify_screenshot

            endpoint = screenshot(control, root, captured[0])
    if endpoint:
        verified = None
        if endpoint["output_overscan"]:
            receipt = lookup(args.bin / "emucap", captured[0], captured[2]["manifest_sha256"], rom)
            verified = receipt["result"]["pixels"]["last_selected_frame"]
        verify_screenshot(root / "final.png", endpoint, verified)
    return captured


def lookup(cli, path, pin, rom, *options, fail=None):
    cmd = [cli, "lookup-snes-ppu-lineage", path, "--manifest-sha256", pin, "--rom", rom, *options]
    return query(cmd, fail)


def query(cmd, fail=None):
    run = subprocess.run(cmd, capture_output=True, text=True)
    if fail:
        assert run.returncode and fail in run.stderr and not run.stdout, run.stderr
        return
    assert run.returncode == 0, run.stderr
    return json.loads(run.stdout)


def check_gap_sites(baseline, grouped):
    """The optional breakdown must account for every missing byte and preserve the receipt."""
    assert grouped["query"].pop("gap_sites") is True
    result = {}
    for reader, stats in grouped["result"]["readers"].items():
        groups = stats.pop("gap_sites")
        assert groups.keys() == stats["unresolved_byte_reads"].keys()
        for gap, group in groups.items():
            sites = group["sites"]
            assert 0 < len(sites) <= 16
            total = sum(s["byte_reads"] for s in sites) + group["other_byte_reads"]
            assert total == stats["unresolved_byte_reads"][gap]
            if gap.endswith("_before_window"):
                (site,) = sites
                assert site["site"] == {"actor": "unobserved"} and site["first_step"] is None
        result[reader] = groups
    assert grouped == baseline
    return result


def check_guest(cli, record, rom, clobber):
    path = Path(record["bundle_path"])
    pin = record["manifest_sha256"]
    assert (path / "snapshots/vram.bin").read_bytes()[:32] == TILE
    wram = (path / "snapshots/wram.bin").read_bytes()
    assert wram[0x1000:0x1020] == wram[0x10000:0x10020] == TILE
    assert wram[0x1200:0x1202] == b"\x25\x96"
    assert (path / "snapshots/cgram.bin").read_bytes()[:2] == b"\x25\x16"
    q = (cli, path, pin, rom, "--reader", "obj_chr", "--address", "0")
    receipt = lookup(*q)
    immediate = receipt["event_block"] in (IMMEDIATE_BLOCK, *SAVE_BLOCKS)
    unresolved = clobber and not immediate
    obj = receipt["result"]["readers"]["obj_chr"]
    assert obj["reads"] > 0
    example = obj["examples"][0]
    assert example["high"]["prg_offset"] == 0x401
    expected = None if clobber else 0x422
    if immediate:
        assert obj["reads_from_prg_operands"] == 0
        assert obj["prg_operand_byte_reads"] == (obj["reads"] if clobber else 0)
        if clobber:
            expected = rom.read_bytes().index(bytes((0xA9, TILE[0], 0x8D, 0, 0x10))) + 1
            first = example["low"]["steps"][0]
            assert first["addressing"] == "immediate" and first["opcode"] == 0xA9
            assert first["bus_address"] == first["pc"] + 1 and expected != 0x422
    assert example["low"]["prg_offset"] == expected
    assert example["high"]["wram_writes"] == 2
    assert [s["kind"] for s in example["high"]["steps"]] == [
        "rom",
        "wram_write",
        "wram",
        "wram_write",
        "wram",
        "vram_write",
    ]
    assert example["high"]["steps"][1]["bus_address"] == 0x2180
    assert example["high"]["steps"][3]["opcode"] == 0x54
    if unresolved:
        assert obj["one_byte_resolved"] == obj["reads"]
        lookup(*q, "--require-wram", fail="no selected word")
    else:
        assert obj["both_via_wram"] == obj["reads"]
        lookup(*q, "--require-wram")
    selected = lookup(*q, "--example-gap", "no_adjacent_load")
    gaps = selected["result"]["readers"]["obj_chr"]
    assert gaps == dict(obj, examples=obj["examples"] if unresolved else [])
    assert selected["query"]["example_gap"] == "no_adjacent_load"
    grouped = lookup(*q, "--example-gap", "no_adjacent_load", "--gap-sites")
    sites = check_gap_sites(selected, grouped)["obj_chr"]
    if unresolved:
        (site,) = sites["no_adjacent_load"]["sites"]
        assert site["byte_reads"] == obj["reads"] and site["first_use"]["lane"] == "low"
        assert site["first_step"] == example["low"]["steps"][0]
    else:
        assert not sites
    palette = lookup(cli, path, pin, rom, "--reader", "palette", "--address", "0", "--require-wram")
    color = palette["result"]["readers"]["palette"]["examples"][0]
    assert color["word_value"] == 0x1625
    assert color["low"]["prg_offset"] == 0x420 and color["high"]["prg_offset"] == 0x421
    assert color["high"]["steps"][0]["value"] == 0x96
    return dict(obj=obj, color=color)


def check_hdma(args, root, movie):
    """A second transfer of the same color must replace both physical origins."""
    rom = root / "hdma.smc"
    fixture(rom, hdma=True)
    rom.write_bytes(bytes([0x3E]) * 512 + rom.read_bytes())
    bundle, manifest, record = capture(args, root / "hdma", rom, args.frames, movie)
    cmd = (args.bin / "emucap", bundle, record["manifest_sha256"], rom)
    lookup(*cmd, fail="expected a linear cartridge")
    frame = manifest["scope"]["f_end"] - 1
    result = lookup(
        *cmd,
        "--copier-header",
        "--frame",
        str(frame),
        "--reader",
        "palette",
        "--address",
        "0",
        "--examples",
        "3",
        "--require-wram",
    )
    assert result["declared_copier_header_bytes"] == 512
    stats = result["result"]["readers"]["palette"]
    assert stats["both_via_wram"] == stats["reads"] and stats["distinct_prg_offsets"] == 4
    assert stats["first_uses"] == 2 and stats["distinct_word_addresses"] == 1
    commits = []
    for i, example in enumerate(stats["examples"]):
        assert example["first_use"]["scanline"] == i + 1 and example["word_value"] == 0x1625
        for lane, name in enumerate(("low", "high")):
            byte = example[name]
            prg = 0x420 + i * 4 + lane
            assert (byte["prg_offset"], byte["file_offset"]) == (prg, prg + 512)
            source, store, read, write, *tail = byte["steps"]
            assert source["kind"] == "rom" and source["opcode"] == 0xAD
            assert store["kind"] == "wram_write" and store["opcode"] == 0x8D
            assert store["offset"] == read["offset"] == 0x1200 + i * 2 + lane
            assert read["kind"] == "wram" and read["target_port"] == write["bus_address"] == 0x2122
            assert read["hdma"] and write["hdma"] and read["channel"] == write["channel"] == 1
            assert write["source_ordinal"] == read["ordinal"]
            assert write["kind"] == ("cgram_latch", "cgram_write")[lane]
            assert tail == ([] if lane else [example["high"]["steps"][-1]])
        commits.append(example["high"]["steps"][-1]["master"])
    a, b = stats["examples"]
    assert commits[0] < a["first_use"]["master"] < commits[1] < b["first_use"]["master"]
    if args.callbacks:
        ref, peer, _ = capture(args, root / "hdma-callbacks", rom, args.frames, movie, semantic=True)
        assert peer["runtime"]["launch_id"] != manifest["runtime"]["launch_id"]
        assert (
            peer["runtime"]["runtime_components_sha256"] == manifest["runtime"]["runtime_components_sha256"]
        )
        compare_callbacks(bundle, ref, frame, False)
        # Split the independent lookups at the second commit, even though
        # neither the address nor the visible 15-bit data changed.
        counts, first = [0, 0], [None, None]
        with (ref / "events/segment-000.ndjson").open("rb") as stream:
            for line in stream:
                e = json.loads(line)
                if e["class"] == CG and e["payload"]["address"] == 0:
                    tick = e["clock"]["tick"]
                    assert tick >= commits[0] and e["payload"]["value"] == 0x1625
                    index = int(tick >= commits[1])
                    if not counts[index]:
                        first[index] = tick
                    counts[index] += 1
        assert counts == [a["reads"], b["reads"]]
        assert first == [a["first_use"]["master"], b["first_use"]["master"]]
    return stats


def extra_readers(args, root, movie, mode):
    rom = root / f"mode{mode}.sfc"
    fixture(rom, mode=mode)
    path, manifest, record = capture(args, root / f"mode{mode}", rom, args.frames, movie)
    last = manifest["scope"]["f_end"] - 1
    base = (args.bin / "emucap", path, record["manifest_sha256"], rom, "--frame", str(last))
    checks = (
        [("mode7_map", 0), ("mode7_chr", TILE[0] * 128 + 1)]
        if mode == 7
        else [("bg_h_offset", 0), ("bg_v_offset", 64)]
    )
    tested = {}
    for key, at in checks:
        result = lookup(*base, "--reader", key, "--address", str(at), "--require-wram")
        stats = result["result"]["readers"][key]
        (example,) = stats["examples"]
        assert example["byte_offset"] == at and example["reads"] == stats["reads"] > 0
        if mode == 7:
            lane = at & 1
            assert stats["read_width_bytes"] == 1 and stats["via_wram"] == stats["reads"]
            assert example["byte_value"] == TILE[lane]
            assert example["byte"]["prg_offset"] == (0x401 if lane else 0x422)
            assert example["first_use"]["pixel_x"] == 0 and example["first_use"]["layer"] == 0
            lookup(*base, "--reader", key, "--address", str(at ^ 1), fail="range or lane")
        else:
            assert stats["read_width_bytes"] == 2 and stats["both_via_wram"] == stats["reads"]
            assert example["word_value"] == int.from_bytes(TILE[:2], "little")
            assert example["low"]["prg_offset"] == 0x422 and example["high"]["prg_offset"] == 0x401
            assert example["first_use"]["layer"] == 2
        tested[key] = stats
    return tested


def check_store_zero(args, root, movie):
    rom = root / "stz.sfc"
    fixture(rom, mode=7, bridge="stz")
    path, manifest, record = capture(args, root / "stz", rom, args.frames, movie)
    base = (args.bin / "emucap", path, record["manifest_sha256"], rom)
    assert (path / "snapshots/vram.bin").read_bytes()[:2] == bytes(2)
    results = {}
    for reader, offset, gap, opcode in (
        ("mode7_map", 0, "store_zero", 0x9E),
        ("mode7_chr", 1, "untracked_writer", 0x8E),
    ):
        cmd = (
            *base,
            "--reader",
            reader,
            "--address",
            str(offset),
            "--frame",
            str(manifest["scope"]["f_end"] - 1),
        )
        stats = lookup(*cmd, "--example-gap", gap)["result"]["readers"][reader]
        assert stats["unresolved"] == stats["reads"] > 0 and stats["via_wram"] == stats["direct"] == 0
        assert stats["reads_from_stz"] == (stats["reads"] if gap == "store_zero" else 0)
        assert stats["unresolved_byte_reads"] == {gap: stats["reads"]}
        (example,) = stats["examples"]
        byte = example["byte"]
        assert byte["unresolved"] == gap and byte["file_offset"] is None and byte["value"] == 0
        assert byte["steps"][0]["opcode"] == opcode and byte["wram_writes"] == 2
        lookup(*cmd, "--require-wram", fail="no selected word")
        results[reader] = stats
    return results


def check_preserved_a(args, root, movie):
    rom = root / "preserved.sfc"
    fixture(rom, mode=7, bridge="preserved")
    receipts = {}
    for case in ("preserved", "basic", "masked"):
        if case == "masked":
            rom = root / "masked.sfc"
            fixture(rom, mode=7, bridge=case)
        block = BLOCK if case == "basic" else args.block
        path, _, record = capture(args, root / case, rom, args.frames, movie, block=block)
        key = (
            args.bin / "emucap",
            path,
            record["manifest_sha256"],
            rom,
            "--reader",
            "mode7_map",
            "--address",
            "0",
        )
        receipt = lookup(*key)
        assert receipt["event_block"] == block
        stats = receipt["result"]["readers"]["mode7_map"]
        assert (path / "snapshots/vram.bin").read_bytes()[:32] == TILE
        assert stats["reads"] > 0
        if case == "preserved":
            assert stats["via_wram"] == stats["reads"]
            low = stats["examples"][0]["byte"]
            assert low["prg_offset"] == 0x422
            assert [
                (s["opcode"], s["accumulator_before"]) for s in low["steps"] if s["kind"] == "preserve_a"
            ] == [(0xFA, int.from_bytes(TILE[:2], "little")), (0xC2, int.from_bytes(TILE[:2], "little"))]
            high = lookup(
                args.bin / "emucap",
                path,
                record["manifest_sha256"],
                rom,
                "--reader",
                "mode7_chr",
                "--address",
                str(TILE[0] * 128 + 1),
            )
            pixel = high["result"]["readers"]["mode7_chr"]
            field = "via_wram" if block in ARITHMETIC_BLOCKS else "unresolved"
            assert pixel[field] == pixel["reads"] > 0
        elif case == "masked" and block in ARITHMETIC_BLOCKS:
            assert stats["computed"] == stats["reads"]
            assert stats["examples"][0]["byte"]["calculation"]["operations"] == ["and_immediate"]
            lookup(*key, "--require-computed")
            lookup(*key, "--require-wram", fail="no selected word")
        else:
            assert stats["unresolved"] == stats["reads"]
            lookup(*key, "--require-wram", fail="no selected word")
        receipts[case] = stats
    return receipts


def check_stack(args, root, movie):
    rom = root / "stack.sfc"
    fixture(rom, mode=7, bridge="stack")
    results = {}
    snapshots = None
    for case in ("stack", "cpu", "rewrite"):
        if case == "rewrite":
            rom = root / "rewrite.sfc"
            fixture(rom, mode=7, bridge=case)
        block = CPU_BLOCK if case == "cpu" else args.block
        path, _, record = capture(args, root / case, rom, args.frames, movie, block=block)
        memories = [digest(path / "snapshots" / name) for name in ("vram.bin", "cgram.bin", "wram.bin")]
        if snapshots is None:
            snapshots = memories
        assert memories == snapshots
        assert (path / "snapshots/wram.bin").read_bytes()[0x1FED:0x1FEF] == TILE[:2]
        assert (path / "snapshots/vram.bin").read_bytes()[:32] == TILE
        source = (args.bin / "emucap", path, record["manifest_sha256"], rom)
        key = (*source, "--reader", "mode7_map", "--address", "0")
        r = lookup(*key)
        assert r["event_block"] == block
        stats = r["result"]["readers"]["mode7_map"]
        byte = stats["examples"][0]["byte"]
        if case == "stack":
            assert stats["via_wram"] == stats["reads"] > 0 and byte["prg_offset"] == 0x422
            assert byte["wram_writes"] == 3
            assert [
                (s["stack_access"], s["lane"], s["offset"]) for s in byte["steps"] if "stack_access" in s
            ] == [("push_a", "low", 0x1FED), ("pull_a", "low", 0x1FED)]
            assert [s["opcode"] for s in byte["steps"] if s["kind"] == "preserve_a"] == [0xC2, 0x8B, 0xAB]
            high = lookup(*source, "--reader", "mode7_chr", "--address", str(TILE[0] * 128 + 1))
            pixel = high["result"]["readers"]["mode7_chr"]
            if block in ARITHMETIC_BLOCKS:
                assert pixel["via_wram"] == pixel["reads"] > 0
                steps = pixel["examples"][0]["byte"]["steps"]
                assert steps[0]["opcode"] == 0xA9 and any(s.get("opcode") == 0xEB for s in steps)
            else:
                assert pixel["unresolved"] == pixel["reads"] > 0
                assert pixel["examples"][0]["byte"]["steps"][0]["stack_access"] == "push_a"
        else:
            assert stats["unresolved"] == stats["reads"] > 0
            assert byte["unresolved"] == ("untracked_writer" if case == "rewrite" else "no_adjacent_load")
            lookup(*key, "--require-wram", fail="no selected word")
        results[case] = stats
    return results


def check_palette_copy(args, root, movie, *, immediate=False):
    """Compare an observed wide copy, the preceding profile and an intervening AND."""
    name = "immediate" if immediate else "index"
    previous, current = (INDEX_BLOCK, IMMEDIATE_BLOCK) if immediate else (STACK_BLOCK, INDEX_BLOCK)
    rom = root / f"{name}.sfc"
    fixture(rom, palette_copy=name)
    origin = rom.read_bytes().index(bytes((0xA9, 0x25, 0x96, 0xC8))) + 1 if immediate else 0x420
    results = {}
    for case in ("copy", "legacy", "masked"):
        if case == "masked":
            rom = root / f"{name}-masked.sfc"
            fixture(rom, palette_copy=name + "-masked")
        block = previous if case == "legacy" else current
        path, _, record = capture(args, root / f"{name}-{case}", rom, args.frames, movie, block=block)
        assert (path / "snapshots/wram.bin").read_bytes()[0x1200:0x1202] == bytes((0x25, 0x96))
        assert (path / "snapshots/cgram.bin").read_bytes()[:2] == bytes((0x25, 0x16))
        key = (
            args.bin / "emucap",
            path,
            record["manifest_sha256"],
            rom,
            "--frame",
            "2",
            "--reader",
            "palette",
            "--address",
            "0",
        )
        receipt = lookup(*key)
        assert receipt["event_block"] == block
        stats = receipt["result"]["readers"]["palette"]
        (word,) = stats["examples"]
        assert word["word_value"] == 0x1625 and stats["reads"] == word["reads"] > 0
        if block != IMMEDIATE_BLOCK:
            assert "reads_from_prg_operands" not in stats
        elif case == "masked":
            assert stats["reads_from_prg_operands"] == stats["prg_operand_byte_reads"] == 0
        if case == "copy":
            assert stats["both_via_wram"] == stats["reads"]
            for i, lane in enumerate(("low", "high")):
                byte = word[lane]
                assert byte["prg_offset"] == origin + i
                steps = byte["steps"]
                assert steps[0]["opcode"] == (0xA9 if immediate else 0xB9) and steps[7]["opcode"] == 0x9D
                if immediate:
                    assert origin != 0x420 and steps[0]["addressing"] == "immediate"
                    assert steps[0]["bus_address"] == steps[0]["pc"] + 1 + i
                    assert stats["reads_from_prg_operands"] == stats["reads"]
                    assert stats["prg_operand_byte_reads"] == 2 * stats["reads"]
                assert [s["opcode"] for s in steps[1:7]] == [0xC8, 0xC8, 0x88, 0xE8, 0xCA, 0xAB]
                assert all(s["accumulator_before"] == 0x9625 for s in steps[1:7])
                first = steps[0]["dispatch_ordinal"]
                assert [s["dispatch_ordinal"] for s in steps[:8]] == list(range(first, first + 8))
            lookup(*key, "--require-wram")
        else:
            assert stats["neither_resolved"] == stats["reads"]
            assert stats["unresolved_byte_reads"] == {"no_adjacent_load": 2 * stats["reads"]}
            lookup(*key, "--require-wram", fail="no selected word")
        results[case] = stats
    assert len({s["reads"] for s in results.values()}) == 1
    return results


def check_wram_operands(args, root, movie):
    """Executing a copy from WRAM retains its writer even when an alias overwrites one operand."""
    results = {}
    for case in ("wram", "wram-rewrite"):
        rom = root / f"{case}.sfc"
        fixture(rom, palette_copy=case)
        path, _, record = capture(args, root / case, rom, args.frames, movie)
        wram = (path / "snapshots/wram.bin").read_bytes()
        assert wram[0x1401:0x1403] == wram[0x1200:0x1202] == bytes((0x25, 0x96))
        key = (
            args.bin / "emucap",
            path,
            record["manifest_sha256"],
            rom,
            "--reader",
            "palette",
            "--frame",
            "2",
            "--address",
            "0",
        )
        stats = lookup(*key)["result"]["readers"]["palette"]
        (word,) = stats["examples"]
        assert word["word_value"] == 0x1625 and word["reads"] == stats["reads"] > 0
        assert stats["reads_from_prg_operands"] == stats["prg_operand_byte_reads"] == 0
        for i, lane in enumerate(("low", "high")):
            byte = word[lane]
            steps = byte["steps"]
            load = next(j for j, s in enumerate(steps) if s.get("addressing") == "immediate")
            fetch = steps[load]
            assert fetch["kind"] == "wram" and fetch["offset"] == 0x1401 + i
            assert fetch["pc"] == 0x7E1400 and fetch["bus_address"] == 0x7E1401 + i
            assert steps[load + 1]["pc"] == 0x7E1403 and steps[load + 1]["offset"] == 0x1200 + i
            if case == "wram-rewrite" and lane == "low":
                assert load == 1 and steps[0]["opcode"] == 0x8E and steps[0]["bus_address"] == 0x1401
                assert byte["prg_offset"] is None and byte["unresolved"] == "untracked_writer"
            else:
                assert load == 2 and steps[0]["target_port"] == 0x2180
                assert byte["prg_offset"] == 0x441 + i and steps[1]["offset"] == 0x1401 + i
        if case == "wram":
            assert stats["both_via_wram"] == stats["reads"]
            lookup(*key, "--require-wram")
        else:
            assert stats["one_byte_resolved"] == stats["reads"]
            lookup(*key, "--require-wram", fail="no selected word")
        results[case] = stats
    assert results["wram"]["reads"] == results["wram-rewrite"]["reads"]
    return results


def reseal(cli, source, rom, block, *, sram=False, arithmetic=False):
    """Keep the outer pin and native hash internally consistent after changing a fact."""
    errors = {
        "native_digest": "native row digest",
        "source": "ROM source mapping",
        "dma": "DMA source ordinal",
        "latch": "CGRAM low byte",
        "read": "renderer read differs",
        "samples": "lineage native counts",
        "generation": "lineage native counts",
        "terminal": "terminal snesVideoRam differs",
    }
    if block in (IMMEDIATE_BLOCK, *SAVE_BLOCKS):
        errors["operand_pc"] = "immediate LDA operand"
    if sram:
        errors = {
            "sram_offset": "SRAM bus mapping",
            "sram_data": "SRAM read differs",
            "sram_commit": "SRAM bus mapping",
            "sram_mapping": "SRAM map changed",
            "sram_counter": "lineage native counts",
            "sram_terminal": "terminal snesSaveRam differs",
        }
    if arithmetic:
        errors = {
            "alu_flags": "arithmetic result or flags differ",
            "alu_result": "arithmetic result or flags differ",
            "alu_address": "arithmetic retirement address differs",
            "alu_width": "arithmetic operand opcode, width or order differs",
            "alu_data": "WRAM read differs",
            "alu_rmw": "RMW result or high-to-low order differs",
            "alu_counter": "lineage native counts",
        }
    if block in SEEDED:
        errors = {
            "native_digest": "native row digest",
            "terminal": "terminal snesVideoRam differs",
            "power_seed": "seed or MT19937 draw interval differs",
            "power_draw_start": "seed or MT19937 draw interval differs",
            "power_draw_vram_end": "seed or MT19937 draw interval differs",
            "power_draw_cgram_end": "seed or MT19937 draw interval differs",
            "power_vram_sha256": "VRAM digest does not select",
            "power_cgram_raw_sha256": "raw CGRAM digest differs",
            "power_cgram_sha256": "masked CGRAM digest differs",
            "power_commits": "power-on history interrupted",
            "power_resets": "power-on history interrupted",
            "power_host_writes": "power-on history interrupted",
            "generation": "power-on history interrupted",
            "later_fill": "PPU power-on evidence changed",
        }
    for kind, message in errors.items():
        with tempfile.TemporaryDirectory(prefix="snes-ppu-lineage-") as tmp:
            path = Path(tmp) / source.name
            shutil.copytree(source, path)
            manifest = json.loads((path / "manifest.json").read_bytes())
            if kind in ("terminal", "sram_terminal"):
                name = "sram" if sram else "vram"
                (member,) = (m for m in manifest["members"] if m["path"] == f"snapshots/{name}.bin")
                data = bytearray((path / member["path"]).read_bytes())
                # The delayed guest never touches the last VRAM byte.
                data[-1 if block in SEEDED else 0x100 if sram else 0] ^= 1
                copy = path / member["path"]
                mode = copy.stat().st_mode & 0o777
                copy.chmod(0o600)
                copy.write_bytes(data)
                copy.chmod(mode)
            else:
                (member,) = (m for m in manifest["members"] if m["role"] == "events")
                stream = path / member["path"]
                native = hashlib.sha256()
                changed = False
                buf = bytearray()
                for line in stream.read_bytes().splitlines(keepends=True):
                    e = json.loads(line)
                    p = e["payload"]
                    if e["class"] in BLOCKS:
                        raw = bytearray.fromhex(p["data"])
                        for i in range(0, len(raw), ROW.size):
                            if changed:
                                break
                            tag = raw[i + 30]
                            at = None
                            if (kind == "sram_commit" and tag == 18) or (kind == "sram_offset" and tag == 17):
                                at = 20
                            if kind == "sram_data" and tag == 17:
                                at = 28
                            if arithmetic:
                                op = raw[i + 31]
                                if tag == 20 and op == 0x0A and kind in ("alu_flags", "alu_result"):
                                    at = 20 if kind == "alu_flags" else 28
                                if tag == 20 and op in (0x0D, 0x1D) and kind == "alu_address":
                                    at = 16
                                if tag == 22 and kind in ("alu_width", "alu_data"):
                                    at = 19 if kind == "alu_width" else 28
                                if tag == 4 and op in (0x2E, 0x3E) and kind == "alu_rmw":
                                    at = 28
                            if kind == "source" and tag == 1:
                                at = 28
                            if kind == "operand_pc" and tag == 1 and raw[i + 31] == 0xA9:
                                at = 24
                            if kind == "dma" and tag == 5:
                                at = 24
                            if kind == "latch" and tag == 7:
                                at = 28
                            if kind == "read" and tag == 9 and raw[i + 20 : i + 24] == bytes(4):
                                at = 28
                            if kind == "samples" and tag == 9:
                                at = 24
                            if at is not None:
                                if kind == "samples":
                                    raw[i + at] += 1 if raw[i + at] < 255 else -1
                                else:
                                    raw[i + at] ^= 1
                                changed = True
                        native.update(raw)
                        line = line.replace(p["data"].encode(), raw.hex().encode())
                    elif (
                        e["class"] == FENCES.get(block, FENCE)
                        and not changed
                        and (kind.startswith("power_") or (kind == "later_fill" and p["closing"]))
                    ):
                        field = "power_vram_sha256" if kind == "later_fill" else kind
                        old = p[field]
                        new = "0" * 64 if isinstance(old, str) else old ^ 1
                        prefix = f'"{field}":'
                        before = (prefix + json.dumps(old)).encode()
                        after = (prefix + json.dumps(new)).encode()
                        assert before in line
                        line = line.replace(before, after)
                        changed = True
                        native = hashlib.sha256()
                    elif e["class"] == FENCES.get(block, FENCE) and p["closing"]:
                        if kind == "native_digest" and not changed:
                            line = line.replace(p["rows_sha256"].encode(), b"0" * 64)
                            changed = True
                        else:
                            line = line.replace(p["rows_sha256"].encode(), native.hexdigest().encode())
                        if kind == "sram_mapping" and not changed:
                            line = line.replace(p["sram_pages_sha256"].encode(), b"0" * 64)
                            changed = True
                        if kind == "sram_counter" and not changed:
                            assert p["sram_reads"] == 2
                            line = line.replace(b'"sram_reads":2', b'"sram_reads":1')
                            changed = True
                        if kind == "alu_counter" and not changed:
                            assert p["alu_reads"] == 8
                            line = line.replace(b'"alu_reads":8', b'"alu_reads":7')
                            changed = True
                        if kind == "generation" and not changed:
                            line = line.replace(b'"host_write_generation":0', b'"host_write_generation":1')
                            changed = True
                        native = hashlib.sha256()
                    buf.extend(line)
                assert changed and len(buf) == member["bytes"]
                stream.write_bytes(buf)
            member["sha256"] = digest(path / member["path"])
            write_json(path / "manifest.json", manifest)
            lookup(cli, path, digest(path / "manifest.json"), rom, "--reader", "palette", fail=message)
    return list(errors)


def compare_callbacks(trace, reference, frame, expect_blank):
    """Use independent full semantic callbacks for three readers in the last frame."""
    expected = Counter()
    first = {}

    def note(dst, points, key, coord, n):
        dst[key] += n
        points.setdefault(key, coord)

    with (trace / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            e = json.loads(line)
            if e["class"] not in BLOCKS or e["frame"] != frame:
                continue
            for tick, _, loc, addr, mult, value, kind, x in ROW.iter_unpack(
                bytes.fromhex(e["payload"]["data"])
            ):
                if kind in (8, 9, 11):
                    note(
                        expected,
                        first,
                        (kind, addr, value),
                        (tick, loc & 65535, loc >> 16 & 15, loc >> 20, x),
                        mult,
                    )
    actual = Counter()
    coords = {}
    pending = None
    with (reference / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            e = json.loads(line)
            cls = e["class"]
            if cls not in (CG, BG, OBJ):
                continue
            assert e["frame"] == frame
            p = e["payload"]
            tick = e["clock"]["tick"]
            if cls == OBJ:
                if p["memory_kind"] != 1:
                    continue
                addr = p["address"]
                if addr % 2 == 0:
                    assert pending is None
                    pending = (addr, p["value"], tick, p["scanline"])
                    continue
                assert pending and pending[0] + 1 == addr and pending[2:] == (tick, p["scanline"])
                key = (9, addr - 1, pending[1] | p["value"] << 8)
                point = tick, p["scanline"], 4, 0, 0
                pending = None
            else:
                key = (8 if cls == BG else 11, p["address"] * 2, p["value"])
                point = tick, p["scanline"], p["layer"], p.get("target", 0), p.get("pixel_x", 0)
            note(actual, coords, key, point, 1)
    assert pending is None and expected == actual and first == coords
    if expect_blank:
        assert not expected
        for bundle in (trace, reference):
            assert json.loads((bundle / "terminal-state.json").read_bytes())["ppu.forcedBlank"] is True
    else:
        assert expected, "no callback reads to compare in the last frame"
    for name in ["vram", "wram", "cgram"]:
        rel = "snapshots/" + name + ".bin"
        assert digest(trace / rel) == digest(reference / rel)
    return {
        name: sum(n for key, n in actual.items() if key[0] == kind)
        for name, kind in [("bg_chr", 8), ("obj_chr", 9), ("palette", 11)]
    }


def movie_rows(movie, frames):
    rows = movie.read_bytes().splitlines(keepends=True)
    assert len(rows) == frames
    for i, row in enumerate(rows):
        assert row.startswith(f"{i}:".encode()) and row.endswith(b"\n")
    return rows


def write_chunk(directory, chunk):
    source = directory / "source.movie"
    source.write_bytes(b"".join(f"{i}:".encode() + r.split(b":", 1)[1] for i, r in enumerate(chunk)))
    return source


def record_chunks(control, status, index, rom, rows, window, block, *, mutate=False):
    """Keep a single managed launch and durably pin every completed interval."""
    root = index.parent
    with index.open("x") as stream:
        for start in range(0, len(rows), window):
            directory = root / "run" / f"w{start:05}"
            directory.mkdir(mode=0o700)
            chunk = rows[start : start + window]
            source = write_chunk(directory, chunk)
            if mutate and start:
                # An identical debugger write must invalidate the seam despite unchanged bytes.
                at = (
                    {"memory_type": "snesSaveRam", "address": 0x100}
                    if block in SAVE_BLOCKS
                    else {"memory_type": "snesWorkRam", "address": 0x1000}
                )
                if block in SEEDED:
                    memory = "snesSpriteRam" if block in WRITERS else "snesVideoRam"
                    at = {"memory_type": memory, "address": 0x100}
                old = control.tool("read_memory", dict(**at, length=1))
                control.tool("write_memory", dict(**at, hex=old["hex"]))
            path, manifest, record = record_window(
                control,
                status,
                directory,
                rom,
                len(chunk),
                source,
                block=block,
                continuation=start > 0,
            )
            scope = manifest["scope"]
            if not start:
                first = scope["f_start"]
                header = dict(origin="reset_release", f_start=first, f_end=first + len(rows))
                print(json.dumps(header), file=stream)
            assert scope["f_start"] == first + start
            assert scope["f_end"] == first + start + len(chunk)
            pin = record["manifest_sha256"]
            ref = dict(bundle_path=campaign_member_path(path, root), manifest_sha256=pin)
            print(json.dumps(ref), file=stream, flush=True)
            print(json.dumps(dict(completed=start + len(chunk), frames=len(rows), pin=pin)), flush=True)
    return index, path, manifest


def record_campaign(args, root, rom, movie, *, mutate=False):
    assert not (mutate and args.content)
    rows = movie_rows(movie, args.frames)
    with session(args, root / "run", rom) as (control, status):
        recorded = record_chunks(
            control, status, root / "campaign.jsonl", rom, rows, args.window, args.block, mutate=mutate
        )
        if args.block in OUTPUTS:
            from snes_ppu_pixels import screenshot

            screenshot(control, root / "run", recorded[1])
        return recorded


def counter_callbacks(args, root, rom, movie):
    """CPU counters forbid warmup. Advance a fresh launch to the preceding native halt."""
    rows = movie_rows(movie, args.frames)
    # Keep the prefix and the final callback bundle under one managed file root.
    with session(args, root, rom) as (control, status):
        (root / "run").mkdir(mode=0o700)
        _, _, prefix = record_chunks(
            control, status, root / "prefix.jsonl", rom, rows[:-1], args.window, INDEXED_ALU_BLOCK
        )
        record = record_window(
            control,
            status,
            root,
            rom,
            1,
            write_chunk(root, rows[-1:]),
            block=args.block,
            semantic=True,
            continuation=True,
            counter=True,
        )
        _, manifest, _ = record
        assert prefix["scope"]["f_end"] == manifest["scope"]["f_start"]
        assert prefix["runtime"]["launch_id"] == manifest["runtime"]["launch_id"]
        return record


def terminal_pins(bundle, manifest):
    pins = {}
    for member in manifest["members"]:
        name = member["path"]
        if name == "terminal-state.json" or name.startswith("snapshots/"):
            assert digest(bundle / name) == member["sha256"]
            pins[name] = member["sha256"]
    expected = {"snapshots/" + s["label"] + ".bin" for s in manifest["request"]["terminal_snapshots"]}
    assert pins.keys() == expected | {"terminal-state.json"}
    return pins


def check_opcode_fetches(opening, closing, fetches, instructions, base, *, opening_fetch=None):
    """The CPU counts dispatch before the bus serves its opcode fetch."""
    first = instructions[0][0] if instructions else closing["master"]
    leading = {}
    if opening_fetch is not None:
        # A cartridge observer also sees opcodes without an AluBegin row.
        assert opening_fetch["number"] == base == opening["cpu"] + 1
        assert opening["master"] <= opening_fetch["tick"] < first
        leading["opening_fetch"] = opening_fetch
    previous = opening["cpu"]
    for tick, number, bus, flags, pc, a, _, opcode in fetches:
        assert previous < number <= closing["cpu"] and bus == pc
        previous = number
        if number <= base:
            # A dispatch from the previous frame is admissible only when its
            # actual opcode was fetched before this frame's first dispatch.
            assert number == base == opening["cpu"] + 1
            assert opening["master"] <= tick < first
            actual = dict(number=number, tick=tick, pc=pc, opcode=opcode)
            if opening_fetch is not None:
                assert actual == opening_fetch
            leading["opening_fetch"] = actual
            continue
        index = number - base - 1
        start, state = instructions[index]
        end = instructions[index + 1][0] if index + 1 < len(instructions) else closing["master"]
        assert start < tick <= end
        assert (pc, opcode, a) == (state["pc"], state["opcode"], state["a"])
        assert flags == state["ps"] | (int(state["emulation"]) << 8)
    assert base == opening["cpu"] + int(bool(leading)), "unattested opcode at opening"
    return leading


def check_counter_boundary(trace, reference, frame, rom):
    """Match both ticks, the independent native counters and complete terminal state."""
    bounds, fetches = [], []
    with (trace / "events/segment-000.ndjson").open("rb") as stream:
        for event in map(json.loads, stream):
            if event["frame"] != frame:
                continue
            if event["class"] in (POWER_FENCE, PIXEL_FENCE, DISPLAY_FENCE, field_profile.FENCE):
                bounds.append(event["payload"])
            elif event["class"] in SEEDED:
                rows = ROW.iter_unpack(bytes.fromhex(event["payload"]["data"]))
                fetches.extend(row for row in rows if row[6] == 19)  # AluBegin at opcode service
    opening, closing = bounds
    assert not opening["closing"] and closing["closing"] and opening["epoch"] == closing["epoch"]
    fences, instructions = [], []
    prg = rom.read_bytes()
    carried = None
    with (reference / "events/segment-000.ndjson").open("rb") as stream:
        for event in map(json.loads, stream):
            assert event["frame"] == frame
            p = event["payload"]
            if event["class"] == "snes_instruction_counter_fence":
                assert p["ordinal"] == len(instructions)
                fences.append((p["closing"], p["epoch"], p["native_count"], event["clock"]["tick"]))
            elif event["class"] == "snes_content_read" and p["operation"] == 2 and not instructions:
                # The preceding dispatch can fetch its opcode after the frame
                # opens. Some opcodes have no AluBegin row in the PPU trace.
                assert len(fences) == 1 and carried is None and p["pc"] == p["bus_address"]
                offset = p["content_offset"]
                assert 0 <= offset < len(prg) and prg[offset] == p["value"]
                carried = dict(
                    number=fences[0][2], tick=event["clock"]["tick"], pc=p["pc"], opcode=p["value"]
                )
            elif event["class"] == "snes_cpu_dispatch":
                assert (
                    len(fences) == 1 and p["ordinal"] == len(instructions) and p["epoch"] == opening["epoch"]
                )
                tick = event["clock"]["tick"]
                assert opening["master"] <= tick <= closing["master"]
                assert not instructions or tick > instructions[-1][0]
                instructions.append((tick, p))
    start, end = fences
    base = start[2]
    assert start == (False, opening["epoch"], base, opening["master"])
    assert end == (True, closing["epoch"], base + len(instructions), closing["master"])
    assert end[2] == closing["cpu"], "closing fetch has no following evidence"
    leading = check_opcode_fetches(opening, closing, fetches, instructions, base, opening_fetch=carried)

    left, right = (json.loads((path / "manifest.json").read_bytes()) for path in (trace, reference))
    assert terminal_pins(trace, left) == terminal_pins(reference, right)
    return dict(
        **leading,
        dispatches=len(instructions),
        opening_tick=opening["master"],
        closing_tick=closing["master"],
        prefix_sha256=digest(reference.parent / "prefix.jsonl"),
    )


def reject_campaigns(args, root, rom, movie, index):
    cli = args.bin / "emucap"
    changed = root / "mutated"
    changed.mkdir(mode=0o700)
    cmd = [cli, "lookup-snes-ppu-lineage-campaign"]
    if args.block in SEEDED:
        edited = root / "edited"
        edited.mkdir(mode=0o700)
        try:
            record_campaign(args, edited, rom, movie, mutate=True)
        except RuntimeError as error:
            assert "unsupported" in str(error) and "SNES PPU lineage requires" in str(error), error
        else:
            raise AssertionError("accepted a debugger write between power-on windows")
        assert len((edited / "campaign.jsonl").read_text().splitlines()) == 2
        assert not (edited / "run/w00001/record.json").exists()
        invalid, _, _ = record_campaign(args, changed, rom, movie)
    else:
        invalid, _, _ = record_campaign(args, changed, rom, movie, mutate=True)
        query([*cmd, invalid, "--rom", rom], "lineage window seam differs")
    query([*cmd, index, "--rom", rom, "--movie-sha256", "0" * 64], "lineage campaign input movie differs")
    header, first, second = map(json.loads, index.read_text().splitlines())
    foreign = json.loads(invalid.read_text().splitlines()[-1])
    foreign["bundle_path"] = "mutated/" + foreign["bundle_path"]
    cases = {
        "missing": ([first], "ends before the requested boundary"),
        "duplicated": ([first, first, second], "lineage origin or frame seam differs"),
        "reordered": ([second, first], "lineage origin or frame seam differs"),
        "foreign": ([first, foreign], "lineage launch, build or cartridge changed"),
        "pin": ([first, dict(second, manifest_sha256="0" * 64)], "manifest digest mismatch"),
    }
    for name, (members, message) in cases.items():
        test = root / f"{name}.jsonl"
        test.write_text("".join(json.dumps(r) + "\n" for r in [header, *members]))
        query([*cmd, test, "--rom", rom], message)
    return ["host_write", "movie", *cases]


def summarize(receipt, tag, expect_blank):
    readers = receipt["result"]["readers"]
    total = staged = 0
    for name, stats in readers.items():
        single = name in ("mode7_map", "mode7_chr")
        assert stats["read_width_bytes"] == (1 if single else 2)
        fields = (
            ("via_wram", "direct", "unresolved")
            if single
            else ("both_via_wram", "both_direct", "mixed_paths", "one_byte_resolved", "neither_resolved")
        )
        if receipt["event_block"] in SAVE_BLOCKS:
            fields += ("via_sram_only",)
            assert stats["rom_reads_via_sram_and_wram"] <= stats[fields[0]]
            assert (
                stats["via_sram_only"] + stats["rom_reads_via_sram_and_wram"] <= stats["rom_reads_via_sram"]
            )
            assert stats["rom_reads_via_sram"] <= stats["reads_with_sram"] <= stats["reads"]
        if receipt["event_block"] in ARITHMETIC_BLOCKS:
            fields += ("computed",)
            assert stats["computed_without_prg"] <= stats["computed_with_stz"] <= stats["computed"]
            assert (
                stats["computed"]
                <= stats["computed_byte_reads"]
                <= stats["read_width_bytes"] * (stats["computed"] + stats.get("one_byte_resolved", 0))
                + stats.get("mixed_power_on", 0)
            )
        if receipt["event_block"] in SEEDED:
            fields += ("power_on", "mixed_power_on")
            whole = stats["read_width_bytes"] * stats["power_on"] + stats["mixed_power_on"]
            assert whole <= stats["power_on_byte_reads"] <= whole + stats.get("one_byte_resolved", 0)
            assert not stats["unresolved_byte_reads"].get("ppu_before_window")
        assert sum(stats[k] for k in fields) == stats["reads"]
        missing = (
            stats["unresolved"] if single else stats["one_byte_resolved"] + 2 * stats["neither_resolved"]
        )
        assert sum(stats["unresolved_byte_reads"].values()) == missing
        if receipt["event_block"] in (IMMEDIATE_BLOCK, *SAVE_BLOCKS):
            width = stats["read_width_bytes"]
            complete = stats["reads_from_prg_operands"]
            operands = stats["prg_operand_byte_reads"]
            assert width * complete <= operands <= width * stats["reads"] - missing
            assert operands - width * complete <= (width - 1) * (stats["reads"] - complete)
            interval = receipt["result"]["interval"]
            assert interval["verified_prg_operand_reads"] <= interval["verified_rom_reads"]
        else:
            assert "reads_from_prg_operands" not in stats and "prg_operand_byte_reads" not in stats
        assert stats["reads_from_stz"] <= stats["unresolved" if single else "neither_resolved"]
        zeros = stats["unresolved_byte_reads"].get("store_zero", 0)
        if single:
            assert stats["reads_from_stz"] == zeros
        else:
            assert 2 * stats["reads_from_stz"] <= zeros
        total += stats["reads"]
        staged += stats[fields[0]]
    if receipt["event_block"] in SEEDED:
        assert receipt["result"]["selected_power_on_reads"] == sum(s["power_on"] for s in readers.values())
    assert staged == receipt["result"]["selected_reads_via_wram"]
    if receipt["event_block"] in OUTPUTS:
        pixels = receipt["result"]["pixels"]
        scope = receipt.get("scope", receipt)
        assert pixels["verified_frames"] == scope["f_end"] - scope["f_start"]
        selected = pixels["selected"]
        assert selected["frames"] == (pixels["verified_frames"] if tag == "full" else 1)
        assert sum(selected["primary_layers"].values()) == selected["active_pixels"]
        assert sum(selected["operands"].values()) == selected["active_pixels"]
        seeded = 0
        if receipt["event_block"] == field_profile.BLOCK:
            coverage = pixels["fields"]["selected"]
            seeded = coverage["zero_seed_pixels"]
            assert sum(v for k, v in coverage.items() if k.endswith("_pixels")) == selected["buffer_pixels"]
            assert coverage["written_pixels"] + coverage["retained_pixels"] == selected["active_pixels"]
        assert selected["active_pixels"] + selected["padding_pixels"] + seeded == selected["buffer_pixels"]
        if receipt["event_block"] in WRITERS:
            writers = pixels["display_writers"]
            assert writers["verified_frames"] == pixels["verified_frames"]
            assert writers["display_writes"] == sum(
                writers[f"{kind}_writes"] for kind in ("cpu", "dma", "hdma")
            )
            (oam,) = (s for s in receipt["terminal_snapshots"] if s["memory_type"] == "snesSpriteRam")
            assert (
                oam["compared_bytes"] == oam["length"] == 544 and oam["sha256"] == writers["last_oam_sha256"]
            )
    if tag == "full":
        assert total == receipt["renderer_reads"] > 0
    elif expect_blank:
        assert total == 0
    return {k: {f: d for f, d in v.items() if f != "examples"} for k, v in readers.items()}


def snapshot_count(receipt):
    if receipt["event_block"] not in SAVE_BLOCKS:
        return 3
    interval = receipt["result"]["interval"]
    for key, name in [("sram_reads", "sram_source_reads"), ("sram_writes", "sram_byte_writes")]:
        assert receipt["closing"][key] - receipt["opening"][key] == interval[name]
    if receipt["event_block"] in ARITHMETIC_BLOCKS:
        for key in ("alu_begins", "alu_ends", "alu_reads"):
            assert receipt["closing"][key] - receipt["opening"][key] == interval[key]
    size = interval["sram_map"]["sram_size"]
    compared = [s for s in receipt["terminal_snapshots"] if s["memory_type"] == "snesSaveRam"]
    assert sum(s["length"] for s in compared) == size
    return 3 + (receipt["event_block"] in WRITERS) + (size + 131071) // 131072


def run_campaign(args, root, rom, movie, inputs):
    recorded = record_campaign(args, root, rom, movie)
    verify_campaign(args, root, rom, movie, inputs, recorded)


def compare_boundaries(index, report, other_index, other_report):
    """Look at every shared halt even when the two launch partitions differ."""

    def collect(path, receipt):
        chain = bytes(32)
        states = {}
        for line in path.read_bytes().splitlines()[1:]:
            ref = json.loads(line)
            bundle = path.parent / ref["bundle_path"]
            raw = (bundle / "manifest.json").read_bytes()
            pin = hashlib.sha256(raw).digest()
            assert pin.hex() == ref["manifest_sha256"]
            chain = hashlib.sha256(b"emucap-snes-ppu-lineage-campaign-v1\0" + chain + pin).digest()
            manifest = json.loads(raw)
            assert manifest["runtime"]["launch_id"] == receipt["launch_id"]
            frame = manifest["scope"]["f_end"] - 1
            assert frame not in states
            pins = terminal_pins(bundle, manifest)
            assert len(pins) == 1 + snapshot_count(receipt)
            states[frame] = pins
        assert chain.hex() == receipt["manifest_chain_sha256"]
        assert len(states) == receipt["windows"]
        return states

    left = collect(index, report)
    right = collect(other_index, other_report)
    shared = sorted(left.keys() & right.keys())
    assert shared and shared[-1] == report["f_end"] - 1 == other_report["f_end"] - 1
    for frame in shared:
        assert left[frame] == right[frame], ("different terminal PPU or memory", frame)
    return shared


def verify_campaign(args, root, rom, movie, inputs, recorded):
    index, path, manifest = recorded
    cli = args.bin / "emucap"
    last = manifest["scope"]["f_end"] - 1
    cmd = [cli, "lookup-snes-ppu-lineage-campaign", index, "--rom", rom, "--movie-sha256", inputs["movie"]]
    out = {}
    for tag, opts in [("full", []), ("last", ["--frame", str(last), "--examples", "8"])]:
        x = query([*cmd, *opts])
        if tag == "full" and args.block in OUTPUTS:
            from snes_ppu_pixels import last_fence, verify_screenshot

            verify_screenshot(
                root / "run/final.png", last_fence(path), x["result"]["pixels"]["last_selected_frame"]
            )
        if not args.content:
            check_gap_sites(x, query([*cmd, *opts, "--gap-sites"]))
        assert x["event_block"] == args.block
        write_json(root / (tag + ".json"), x)
        assert x["windows"] == len(range(0, args.frames, args.window))
        assert x["checked_snapshot_members"] == snapshot_count(x) * x["windows"] and x["renderer_reads"] > 0
        assert x["input_movie_sha256"] == inputs["movie"] and x["media_sha256"] == inputs["media"]
        if args.compare:
            peer = json.loads((args.compare / (tag + ".json")).read_bytes())
            assert peer["launch_id"] != x["launch_id"]
            peer_movie = peer["input_movie_sha256"] if "windows" in peer else peer["input_movie"]["sha256"]
            assert peer_movie == inputs["movie"]
            for key in (
                "runtime_components_sha256",
                "media_sha256",
                "opening",
                "closing",
                "event_block",
                "native_rows_sha256",
                "native_rows",
                "renderer_reads",
                "terminal_snapshots",
                "query",
                "result",
            ):
                assert x[key] == peer[key], (tag, key)
            if tag == "full" and "windows" in peer:
                out["matched_boundaries"] = compare_boundaries(
                    index, x, args.compare / "campaign.jsonl", peer
                )
            out["peer_launch"] = peer["launch_id"]
        out[tag] = summarize(x, tag, args.expect_blank)
        print(json.dumps(dict(verified=tag, native=x["native_rows_sha256"])), flush=True)
    if not args.content:
        if args.block in SEEDED:
            second = json.loads(index.read_text().splitlines()[-1])
            lookup(
                cli,
                path,
                second["manifest_sha256"],
                rom,
                "--require-power-on",
                fail=(
                    "display writers require a continuous campaign"
                    if args.block in WRITERS
                    else "power-on recording from reset_release"
                ),
            )
            query([*cmd, "--require-power-on"])
        out["rejected"] = reject_campaigns(args, root, rom, movie, index)
    if args.callbacks:
        if args.counter_callbacks:
            ref, mref, rref = counter_callbacks(args, root / "callbacks", rom, movie)
            out["counter_boundary"] = check_counter_boundary(path, ref, last, rom)
        else:
            ref, mref, rref = capture(args, root / "callbacks", rom, args.frames, movie, semantic=True)
        assert mref["runtime"]["launch_id"] != manifest["runtime"]["launch_id"]
        assert (
            mref["runtime"]["runtime_components_sha256"] == manifest["runtime"]["runtime_components_sha256"]
        )
        out["callback_counts"] = compare_callbacks(path, ref, last, args.expect_blank)
        out["callback_pin"] = rref["manifest_sha256"]
    assert digest(rom) == inputs["media"] and digest(movie) == inputs["movie"]
    assert digest(cli) == inputs["cli"] and digest(args.bin / "emucap-mcp") == inputs["control"]
    if args.field_cycle:
        from snes_ppu_field_cycle import check_handoff, verify

        out["cycle"] = verify(index, args.frames)
        if "matched_boundaries" in out:
            out["cycle"]["overscan_handoff"] = check_handoff(
                cli, query, root, args.compare, out["matched_boundaries"], x["manifest_chain_sha256"]
            )
    out["index_sha256"] = digest(index)
    out["manifest_chain_sha256"] = x["manifest_chain_sha256"]
    write_json(root / "passed.json", out)
    print(json.dumps(dict(index=out["index_sha256"], last=out["last"], callbacks=out.get("callback_counts"))))


def check_startup_write(args, root, movie, reference):
    """A same-value write before the first fence must defeat a matching boot hash."""
    cli = args.bin / "emucap"
    expected = (reference / "snapshots/vram.bin").read_bytes()
    pins = {}
    for name, port, block in (("address", 0x2116, POWER_BLOCK), ("data", 0x2118, INDEXED_ALU_BLOCK)):
        rom = root / f"startup-{name}.sfc"
        fixture(rom, palette_copy="sram-mvn", power_on=True, startup=(port, expected[0x100]))
        path, _, record = capture(args, root / f"startup-{name}", rom, args.frames, movie, block=block)
        assert (path / "snapshots/vram.bin").read_bytes() == expected
        pins[name] = record["manifest_sha256"]
        view = lookup(cli, path, pins[name], rom)
        assert view["opening"]["commits"] == 0
        assert view["closing"]["commits"] == 33 + (port == 0x2118)
    refused = root / "startup-refused"
    try:
        capture(args, refused, root / "startup-data.sfc", args.frames, movie, block=POWER_BLOCK)
    except RuntimeError as error:
        assert "recording_failed" in str(error) and "discontinuous PPU power-on history" in str(error), error
    else:
        raise AssertionError("accepted an earlier same-value PPU write")
    assert not (refused / "record.json").exists() and not list(refused.glob("capture-*/manifest.json"))
    return pins


def check_last_word(args, root, movie, reference):
    """Make a same-value write to $ffff replace only the high byte's origin."""
    word = (reference / "snapshots/vram.bin").read_bytes()[-2:]
    checks = {}
    for name, port in (("address", 0x2117), ("data", 0x2119)):
        rom = root / f"edge-{name}.sfc"
        fixture(rom, palette_copy="sram-mvn", power_on=True, last_word=(port, word[1]))
        path, _, record = capture(args, root / f"edge-{name}", rom, args.frames, movie)
        pin = record["manifest_sha256"]
        cmd = (args.bin / "emucap", path, pin, rom, "--reader", "bg_chr", "--address", "65534")
        receipt = lookup(*cmd)
        stats = receipt["result"]["readers"]["bg_chr"]
        sample = stats["examples"][0]
        assert stats["reads"] > 0 and sample["word_value"] == int.from_bytes(word, "little")
        assert sample["low"]["power_on"]["byte_offset"] == 0xFFFE
        high = sample["high"]
        assert high["value"] == word[1]
        checks[name] = dict(
            pin=pin,
            reads=stats["reads"],
            vram=digest(path / "snapshots/vram.bin"),
            writes=receipt["result"]["interval"]["vram_byte_writes"],
        )
        if name == "address":
            assert stats["power_on"] == stats["reads"] and stats["mixed_power_on"] == 0
            assert high["power_on"]["byte_offset"] == 0xFFFF
            lookup(*cmd, "--require-power-on")
        else:
            assert stats["mixed_power_on"] == stats["reads"] and stats["power_on"] == 0
            assert stats["power_on_byte_reads"] == stats["reads"]
            assert "power_on" not in high and rom.read_bytes()[high["prg_offset"]] == word[1]
            load, store = high["steps"]
            assert load["kind"] == "rom" and load["addressing"] == "immediate"
            assert load["offset"] == high["prg_offset"] and load["value"] == word[1]
            assert store["kind"] == "vram_write" and store["bus_address"] == 0x2119
            assert store["offset"] == 0xFFFF and store["value"] == word[1]
            assert load["master"] < store["master"] < sample["first_use"]["master"]
            lookup(*cmd, "--require-power-on", fail="no selected read comes entirely from power-on")
    assert checks["address"]["reads"] == checks["data"]["reads"]
    assert checks["address"]["vram"] == checks["data"]["vram"]
    assert checks["address"]["writes"] + 1 == checks["data"]["writes"]
    return checks


def check_power(args, root, rom, movie, record):
    """Require actual boot lanes and the unchanged older profile on the same input."""
    cli = args.bin / "emucap"
    base = (cli, Path(record["bundle_path"]), record["manifest_sha256"], rom)
    powered = lookup(*base, "--require-power-on")
    result = powered["result"]
    readers = result["readers"]
    assert readers["palette"]["power_on"] > 0 and readers["bg_chr"]["power_on"] > 0
    for name, stats in readers.items():
        for example in stats["examples"]:
            for lane in ("low", "high"):
                byte = example[lane]
                source = byte["power_on"]
                assert source["byte_offset"] == example["byte_offset"] + (lane == "high")
                assert source["memory_type"] == ("snesCgRam" if name == "palette" else "snesVideoRam")
                assert source["mask"] == (127 if name == "palette" and lane == "high" else 255)
                assert byte["value"] == source["raw_byte"] & source["mask"]
                assert not byte["steps"] and byte["prg_offset"] is None and byte["unresolved"] is None
    for name in ("obj_chr", "palette"):
        lookup(
            *base,
            "--reader",
            name,
            "--address",
            "0",
            "--require-power-on",
            fail="no selected read comes entirely from power-on",
        )
    path, _, legacy = capture(args, root / "indexed", rom, args.frames, movie, block=INDEXED_ALU_BLOCK)
    previous = (cli, path, legacy["manifest_sha256"], rom)
    old = lookup(*previous)
    lookup(*previous, "--require-power-on", fail="power-on recording from reset_release")
    for key in ("native_rows_sha256", "native_rows", "renderer_reads", "opening", "closing"):
        assert old[key] == powered[key]
    for name, stats in readers.items():
        prior = old["result"]["readers"][name]
        assert prior["unresolved_byte_reads"].get("ppu_before_window", 0) == stats["power_on_byte_reads"]
    return {
        "reads": result["selected_power_on_reads"],
        "fills": result["interval"]["power_on"],
        "indexed_pin": legacy["manifest_sha256"],
        "startup_controls": check_startup_write(args, root, movie, base[1]),
        "last_word": check_last_word(args, root, movie, base[1]),
    }


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="fresh private run directory")
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build")
    parser.add_argument("--display", action="store_true", help="run the same recording in the Mesen GUI")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--content", type=Path, help="optional operator-owned unheadered linear cartridge")
    source.add_argument(
        "--field-cycle",
        action="store_true",
        help="generate a repeating eight-mode --fields campaign and predict every output",
    )
    parser.add_argument("--frames", type=int, default=2)
    parser.add_argument("--movie", type=Path, help="port 0 movie for all requested frames, default neutral")
    parser.add_argument(
        "--callbacks", action="store_true", help="independently record the last frame's full callbacks"
    )
    parser.add_argument(
        "--counter-callbacks",
        action="store_true",
        help="compare last-frame callbacks and all terminal state at the same native halt (--power-on, --pixels, --display-writers or --fields with --window)",
    )
    parser.add_argument(
        "--expect-blank",
        action="store_true",
        help="require zero last-frame reads and forced blank in both observations",
    )
    parser.add_argument("--window", type=int, help="record a campaign with this many frames per member")
    parser.set_defaults(block=BLOCK)
    profiles = parser.add_mutually_exclusive_group()
    profiles.add_argument(
        "--accumulator",
        dest="block",
        action="store_const",
        const=CPU_BLOCK,
        help="include observed accumulator-preserving CPU dispatches",
    )
    profiles.add_argument(
        "--stack",
        dest="block",
        action="store_const",
        const=STACK_BLOCK,
        help="also trace accumulator saves and restores through stack bytes",
    )
    profiles.add_argument(
        "--index-steps",
        dest="block",
        action="store_const",
        const=INDEX_BLOCK,
        help="add INX, INY, DEX and DEY to the stack profile",
    )
    profiles.add_argument(
        "--immediate",
        dest="block",
        action="store_const",
        const=IMMEDIATE_BLOCK,
        help="also record actual LDA immediate operand reads",
    )
    profiles.add_argument(
        "--sram",
        dest="block",
        action="store_const",
        const=SRAM_BLOCK,
        help="track physical SRAM accesses and include private terminal save RAM snapshots",
    )
    profiles.add_argument(
        "--alu",
        dest="block",
        action="store_const",
        const=ALU_BLOCK,
        help="include accumulator arithmetic, data operands and retirement checks with the SRAM profile",
    )
    profiles.add_argument(
        "--indexed-alu",
        dest="block",
        action="store_const",
        const=INDEXED_ALU_BLOCK,
        help="also observe absolute X-indexed arithmetic and BRA dispatches",
    )
    profiles.add_argument(
        "--power-on",
        dest="block",
        action="store_const",
        const=POWER_BLOCK,
        help="record the seeded PPU fills and physical commits from power-on, including indexed arithmetic",
    )
    profiles.add_argument(
        "--pixels",
        dest="block",
        action="store_const",
        const=PIXEL_BLOCK,
        help="include progressive output pixels and compare the final frozen screenshot",
    )
    profiles.add_argument(
        "--display-writers",
        dest="block",
        action="store_const",
        const=DISPLAY_BLOCK,
        help="include OAM, sprite columns and CPU or DMA display writes in the pixel replay",
    )
    profiles.add_argument(
        "--fields",
        dest="block",
        action="store_const",
        const=field_profile.BLOCK,
        help="track interlaced and progressive output from reset, including copied rows and OBJ field parity",
    )
    parser.add_argument(
        "--compare", type=Path, help="require an independent peer's full and final-frame receipts"
    )
    args = parser.parse_args()
    if args.counter_callbacks:
        if not args.window or args.block not in SEEDED:
            parser.error(
                "--counter-callbacks requires --power-on, --pixels, --display-writers or --fields with --window"
            )
        args.callbacks = True
    if args.expect_blank and not (args.content and args.callbacks):
        parser.error("--expect-blank requires --callbacks with operator content")
    if args.window is not None and not 1 <= args.window < args.frames:
        parser.error("Window size must be smaller than the total frame count")
    if args.compare and not args.window:
        parser.error("--compare requires --window")
    if args.field_cycle:
        if args.block != field_profile.BLOCK or not args.window or args.frames < 10 or args.movie:
            parser.error("--field-cycle requires --fields, --window, at least 10 frames and neutral input")
        args.content = args.output / "cycle.sfc"
    if not (2 <= args.frames <= 5000) or (not args.content and (args.frames != 2 or args.movie)):
        parser.error("The generated probe uses two neutral frames")
    args.bin = args.bin.resolve()
    root = args.output.resolve()
    root.mkdir(parents=True, mode=0o700)
    rom = args.content.resolve() if args.content else root / "probe.sfc"
    if args.field_cycle:
        field_profile.guest(rom, fixture, "cycle")
    # A split campaign and a single window must run the same guest.
    palette_copy = "sram-mvn" if args.block in SAVE_BLOCKS else None
    if not args.content:
        fixture(rom, palette_copy=palette_copy, power_on=args.block in SEEDED)
    movie = root / "input.movie"
    if args.movie:
        shutil.copyfile(args.movie, movie)
    else:
        movie.write_bytes("".join(f"{i}:\n" for i in range(args.frames)).encode())
    cli = args.bin / "emucap"
    inputs = dict(
        media=digest(rom),
        movie=digest(movie),
        cli=digest(cli),
        control=digest(args.bin / "emucap-mcp"),
        frames=args.frames,
        expected_build=args.expected_build,
        callbacks=args.callbacks,
        block=args.block,
        expect_blank=args.expect_blank,
        window=args.window,
    )
    if args.counter_callbacks:
        inputs["counter_callbacks"] = True
    if args.field_cycle:
        inputs["field_cycle"] = True
    write_json(root / "inputs.json", inputs)
    if args.window:
        run_campaign(args, root, rom, movie, inputs)
        return
    a, ma, ra = capture(args, root / "first", rom, args.frames, movie)
    b, mb, rb = capture(args, root / "second", rom, args.frames, movie)
    assert ma["capture_id"] != mb["capture_id"] and ma["runtime"]["launch_id"] != mb["runtime"]["launch_id"]
    for key in (
        "runtime_components_sha256",
        "emulator_patchset_sha256",
        "capability_revision",
        "execution_profile",
    ):
        assert ma["runtime"][key] == mb["runtime"][key]
    assert ma["members"] == mb["members"]
    restored, archive = archive_round_trip(cli, root, b, mb, rb)
    last = ma["scope"]["f_end"] - 1
    out = {}
    for tag, opts in [("full", []), ("last", ["--frame", str(last), "--examples", "8"])]:
        x = lookup(cli, a, ra["manifest_sha256"], rom, *opts)
        assert x["event_block"] == args.block
        y = lookup(cli, restored, rb["manifest_sha256"], rom, *opts)
        assert {k: v for k, v in x.items() if k not in ("manifest_sha256", "capture_id", "launch_id")} == {
            k: v for k, v in y.items() if k not in ("manifest_sha256", "capture_id", "launch_id")
        }
        assert x["renderer_reads"] > 0 and len(x["terminal_snapshots"]) == snapshot_count(x)
        write_json(root / (tag + ".json"), x)
        out[tag] = summarize(x, tag, args.expect_blank)
    if not args.content:
        out["known"] = check_guest(cli, ra, rom, False)
        out["rejected"] = reseal(cli, a, rom, args.block)
    if not args.content and args.block == DISPLAY_BLOCK:
        from snes_display_writers import check_display

        out["writers"] = check_display(args, root, fixture, capture, lookup)
    if not args.content and args.block == field_profile.BLOCK:
        out["fields"] = field_profile.check(args, root, fixture, capture, lookup, record_campaign, query)
    elif not args.content and args.block in OUTPUTS:
        from snes_ppu_pixels import check_pixels

        out["pixels"] = check_pixels(
            args, root, rom, movie, ra, fixture=fixture, capture=capture, lookup=lookup
        )
    elif not args.content and args.block == POWER_BLOCK:
        out["power_on"] = check_power(args, root, rom, movie, ra)
    elif not args.content:
        other = root / "same-value.sfc"
        fixture(other, True, palette_copy=palette_copy)
        z, mz, rz = capture(args, root / "overwrite", other, args.frames, movie)
        out["same_value"] = check_guest(cli, rz, other, True)
        for name in ("wram", "vram", "cgram"):
            path = "snapshots/" + name + ".bin"
            assert digest(a / path) == digest(z / path)
        lookup(cli, a, ra["manifest_sha256"], other, fail="cartridge identity differs")
        lookup(cli, a, rz["manifest_sha256"], rom, fail="manifest digest mismatch")
        out["hdma"] = check_hdma(args, root, movie)
        out["stz"] = check_store_zero(args, root, movie)
        for mode in (7, 2):
            out[f"mode{mode}"] = extra_readers(args, root, movie, mode)
        if args.block != BLOCK:
            out["accumulator"] = check_preserved_a(args, root, movie)
        if args.block in (STACK_BLOCK, INDEX_BLOCK, IMMEDIATE_BLOCK, *SAVE_BLOCKS):
            out["stack"] = check_stack(args, root, movie)
        if args.block in (INDEX_BLOCK, IMMEDIATE_BLOCK, *SAVE_BLOCKS):
            out["index_steps"] = check_palette_copy(args, root, movie)
        if args.block in (IMMEDIATE_BLOCK, *SAVE_BLOCKS):
            out["immediate"] = check_palette_copy(args, root, movie, immediate=True)
            out["wram_operands"] = check_wram_operands(args, root, movie)
        if args.block in SAVE_BLOCKS:
            from snes_ppu_sram import check_sram

            out["sram"] = check_sram(
                args, root, movie, fixture=fixture, capture=capture, lookup=lookup, reseal=reseal
            )
        if args.block in ARITHMETIC_BLOCKS:
            from snes_ppu_alu import check_arithmetic

            indexed = args.block == INDEXED_ALU_BLOCK
            out["arithmetic"] = check_arithmetic(
                args,
                root,
                movie,
                fixture=fixture,
                capture=capture,
                lookup=lookup,
                reseal=reseal,
                indexed=indexed,
                previous=ALU_BLOCK if indexed else SRAM_BLOCK,
            )
    if args.callbacks:
        ref, mref, rref = capture(args, root / "callbacks", rom, args.frames, movie, semantic=True)
        assert mref["runtime"]["runtime_components_sha256"] == ma["runtime"]["runtime_components_sha256"]
        out["callback_counts"] = compare_callbacks(a, ref, last, args.expect_blank)
        out["callback_pin"] = rref["manifest_sha256"]
    assert digest(rom) == inputs["media"] and digest(movie) == inputs["movie"]
    assert digest(cli) == inputs["cli"] and digest(args.bin / "emucap-mcp") == inputs["control"]
    out["pins"] = [ra["manifest_sha256"], rb["manifest_sha256"]]
    out["archive_sha256"] = archive["archive_sha256"]
    write_json(root / "passed.json", out)
    print(json.dumps({"pins": out["pins"], "last": out["last"], "callbacks": out.get("callback_counts")}))


if __name__ == "__main__":
    main()
