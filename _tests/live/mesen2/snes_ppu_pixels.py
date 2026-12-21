"""Independent SNES display checks for the opt-in progressive pixel profile."""

import hashlib
import json
from pathlib import Path
import shutil
import struct
import tempfile
import zlib

from recording_archive import digest
import snes_display_writers as display
import snes_ppu_fields as fields

FENCE = "snes_ppu_lineage_pixel_fence"
OUTPUT = "snes_ppu_output_block"


def last_fence(bundle):
    last = None
    with (bundle / "events/segment-000.ndjson").open("rb") as events:
        for line in events:
            if b'"output_sha256"' in line:
                event = json.loads(line)
                assert event["class"] in (FENCE, display.FENCE, fields.FENCE)
                last = event["payload"]
    assert last and last["closing"]
    return last


def frozen_png(control, root, frame):
    """Pin the independent RGB screenshot at the frozen native boundary."""
    path = root / "final.png"
    result = control.tool("screenshot", {"save_path": str(path)})
    assert result["provenance"]["sha256"] == digest(path)
    status = control.tool("status", {})
    assert status["state"] == "frozen" and status["frame"] == frame
    return path


def screenshot(control, root, bundle):
    endpoint = last_fence(bundle)
    frozen_png(control, root, endpoint["output_frame"])
    return endpoint


def verify_screenshot(path, endpoint, verified=None):
    # Mesen's unfiltered RGB8 PNG writer uses filter 0. Refuse a different
    # filter or a scaled image, since either would change the comparison.
    png = path.read_bytes()
    assert png[:8] == b"\x89PNG\r\n\x1a\n"
    pos = 8
    body = bytearray()
    width = endpoint["output_width"]
    scale = width // 256
    height = None
    while pos < len(png):
        n, kind = struct.unpack_from(">I4s", png, pos)
        payload = png[pos + 8 : pos + 8 + n]
        assert zlib.crc32(kind + payload) == struct.unpack_from(">I", png, pos + 8 + n)[0]
        if kind == b"IHDR":
            assert height is None and payload[8:] == b"\x08\x02\0\0\0"
            w, height = struct.unpack_from(">II", payload)
            assert w == width and height in (224 * scale, 239 * scale)
        if kind == b"IDAT":
            body.extend(payload)
        pos += 12 + n
    assert pos == len(png) and kind == b"IEND" and width in (256, 512)
    top = 0 if height == 239 * scale else 7 * scale
    stride = 3 * width + 1
    raw = zlib.decompress(body)
    assert len(raw) == stride * height
    buf = bytearray(width * 239 * scale * 2)
    for y in range(height):
        row = raw[y * stride : (y + 1) * stride]
        assert row[0] == 0
        for x, (r, g, b) in enumerate(struct.iter_unpack("BBB", row[1:])):
            assert all(c == ((c & 248) | (c >> 5)) for c in (r, g, b))
            value = (r >> 3) | ((g >> 3) << 5) | ((b >> 3) << 10)
            struct.pack_into("<H", buf, ((y + top) * width + x) * 2, value)
    if top and endpoint["output_overscan"]:
        # The default video configuration crops active overscan. Validate
        # the exact visible rows against the independently replayed buffer.
        assert verified and verified["overscan"] and verified["frame"] + 1 == endpoint["output_frame"]
        assert verified["output_sha256"] == endpoint["output_sha256"]
        assert verified["pixels_sha256"] == endpoint["pixels_sha256"]
        crop = buf[top * width * 2 : (top + height) * width * 2]
        assert hashlib.sha256(crop).hexdigest() == verified["crop_224_sha256"]
        return crop
    assert hashlib.sha256(buf).hexdigest() == endpoint["output_sha256"]
    return buf


def display_probe(case, rom, write, transfer, *, change_bank=False):
    """Produce solid tiles at distinct addresses. Keep identical colors in two priority tests."""

    def vram(word, offset, data):
        rom[offset : offset + len(data)] = data
        write(0x2115, 0x80)
        write(0x2116, word & 255)
        write(0x2117, word >> 8)
        transfer(0x2118, 1, 0x8000 + offset, len(data))

    def color(slot, rgb):
        write(0x2121, slot)
        write(0x2122, rgb & 255)
        write(0x2122, rgb >> 8)

    mode = {"mode2": 2, "direct": 3, "mode4": 4, "wide": 5, "mode6": 6, "mode7": 7}.get(case, 0)
    direct = mode in (3, 4)
    wide = mode in (5, 6)
    blend = case in ("half", "pseudo") or wide
    write(0x2105, mode)
    write(0x2106, 0x31 if case == "mosaic" else 0)
    write(0x2107, 4)
    write(0x2108, 8)
    write(0x210B, 0)
    for reg in range(0x210D, 0x2111):
        write(reg, 0)
        write(reg, 0)
    for reg in range(0x2123, 0x212C):
        write(reg, 0)
    write(0x212E, 0)
    write(0x212F, 0)
    write(0x2133, {"interlaced": 1, "overscan": 4, "pseudo": 8}.get(case, 0))
    if mode in (2, 4, 6):
        # Give the offset-per-tile fetches their own cleared BG3 table.
        write(0x2109, 12)
        for reg in (0x2111, 0x2112):
            write(reg, 0)
            write(reg, 0)
        vram(0xC00, 0x1800, bytes(2048))
    if mode == 7:
        for reg in range(0x211B, 0x2121):
            write(reg, 0)
            write(reg, 0)
        write(0x211A, 0)
        vram(0, 0x600, bytes((0, 1)) * 64)
    else:
        # Bit 14 mirrors the winning tile in the mosaic case. Priority bit
        # 13 alone selects one of two equal-valued but distinct palette reads.
        first = 0x1C00 if direct else {"front": 0x2000, "mosaic": 0x4000}.get(case, 0)
        vram(0x400, 0x800, struct.pack("<H", first) * 1024)
        if change_bank:
            assert case in ("front", "behind")
            rom[0xC95] ^= 4  # Tile (10, 18), palette 0 -> 1. Keep its priority.
        vram(0x800, 0x1000, struct.pack("<H", 0x2000) * 1024)
        planes = b"\xff\0" * 8 + bytes(16)
        if direct:
            planes += b"\0\xff" * 8 + b"\xff\0" * 8
        elif wide:
            planes = (b"\xaa\x55" * 8 + bytes(16)) * 2
        elif case == "overscan":
            # One stripe per tile makes a one-line shift of the PNG crop observable.
            planes = b"\xff\0" + b"\0\xff" * 7
        vram(0, 0x600, planes)
    color(1, 0x119C)
    color(2, 0x001F)
    color(33, 0x119C if case in ("front", "behind") else 0x08C8)
    write(0x212C, 3 if case in ("front", "behind") else 1)
    write(0x212D, 1 if wide else 2 if blend else 0)
    write(0x2130, 2 if blend else 1 if direct else 0)
    write(0x2131, 0x41 if blend else 0)
    if case == "window":
        write(0x2125, 0x20)
        write(0x2126, 64)
        write(0x2127, 127)
        write(0x2130, 0x80)
        write(0x2131, 0x81)
        write(0x2132, 0xE5)
        return 9
    return 15


def corrupt_pixels(cli, bundle, rom, lookup):
    """Rebuild event, member and manifest digests, then challenge the inner checks."""
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    (member,) = (m for m in manifest["members"] if m["role"] == "events")
    (terminal,) = (c for c in manifest["terminal"]["event_classes"] if c["id"] in (OUTPUT, display.OUTPUT))
    output = terminal["id"]
    fence = FENCE if output == OUTPUT else display.FENCE
    path = member["path"]
    events = list(map(json.loads, (bundle / path).read_bytes().splitlines()))
    frame = manifest["scope"]["f_end"] - 1
    start = next(i for i, e in enumerate(events) if e["class"] == output and e["frame"] == frame)
    end = next(i for i, e in enumerate(events[start:], start) if e["class"] == fence)
    template = events[start]
    packed = b"".join(bytes.fromhex(e["payload"]["data"]) for e in events[start:end])
    length = events[end]["payload"]["pixel_bytes"]
    raw = zlib.decompress(packed[:length])
    side = packed[length:]
    assert bool(side) == (output == display.OUTPUT)
    # The front BG is solid and mirrored only in the separate mosaic case.
    offset = (100 * 256 + 83) * 80
    assert raw[offset + 26] == 0
    errors = {
        "map": "pixel source kind",
        "missing": "selected BgMap has no fetch",
        "priority": "BG tile bit, scroll or priority",
        "bit": "BG tile bit, scroll or priority",
        "palette": "pixel palette index or RGB",
        "eligibility": "color math eligibility",
        "clock": "render cut or clock",
        "cut": "pixel source kind, time",
        "brightness": "reconstructed SNES pixels differ",
        "hash": "reconstructed SNES pixels differ",
        "length": "closing fence or compressed digest differs",
        "offset": "invalid SNES output block length or offset",
        "digest": "closing fence or compressed digest differs",
        "trailing": "truncated, extra or oversized",
        "short": "truncated, extra or oversized",
    }
    with tempfile.TemporaryDirectory(dir=bundle.parent) as tmp:
        altered = Path(tmp) / bundle.name
        shutil.copytree(bundle, altered)
        for case, message in errors.items():
            data = bytearray(raw)
            if case == "map":
                data[offset : offset + 4] = data[offset + 4 : offset + 8]
            elif case == "missing":
                struct.pack_into("<I", data, offset, 0)
            elif case in ("priority", "bit", "palette", "eligibility", "brightness"):
                byte = {"priority": 27, "bit": 28, "palette": 24, "eligibility": 78, "brightness": 75}[case]
                data[offset + byte] ^= 1
            elif case in ("cut", "clock"):
                struct.pack_into("<I", data, offset + (64 if case == "cut" else 68), 0)
            payload = zlib.compress(data[:-1] if case == "short" else data, 1)
            if case == "trailing":
                payload += zlib.compress(b"")
            combined = payload + side
            blocks = [
                dict(template, payload=dict(offset=i, data=combined[i : i + 8192].hex()))
                for i in range(0, len(combined), 8192)
            ]
            if case == "offset":
                blocks[1]["payload"]["offset"] -= 1
            closing = dict(
                events[end]["payload"],
                pixel_bytes=len(payload),
                pixels_sha256=hashlib.sha256(payload).hexdigest(),
            )
            if case == "hash":
                closing["output_sha256"] = "0" * 64
            if case == "digest":
                closing["pixels_sha256"] = "0" * 64
            if case == "length":
                closing["pixel_bytes"] += 1
            altered_events = (
                events[:start] + blocks + [dict(events[end], payload=closing)] + events[end + 1 :]
            )
            encoded = b"".join(
                json.dumps(dict(event, sequence=i), separators=(",", ":")).encode() + b"\n"
                for i, event in enumerate(altered_events)
            )
            (altered / path).write_bytes(encoded)
            terminal["observed"] = sum(e["class"] == output for e in altered_events)
            member.update(records=len(altered_events), bytes=len(encoded), sha256=digest(altered / path))
            manifest["counters"].update(events=len(altered_events), bytes=len(encoded))
            (altered / "manifest.json").write_text(json.dumps(manifest))
            # Select the first (blank) frame. Every later frame must still be checked.
            lookup(cli, altered, digest(altered / "manifest.json"), rom, "--frame", "1", fail=message)
    return list(errors)


def check_obj_paths(lookup, query):
    request = (
        "--pixel",
        "1,35,97",
        "--pixel",
        "2,102,223",
        "--pixel",
        "2,207,95",
        "--pixel",
        "2,35,97",
        "--pixel",
        "2,0,0",
    )
    pixels = lookup(*query, *request)["result"]["pixels"]
    blank, mixed, background, untouched, border = pixels["examples"]
    assert blank["main"]["layer"] == "forced_blank" and not blank["composition"]["color_inputs"]
    assert border["padding"] and border["bgr555"] == 0 and "main" not in border
    assert background["main"]["layer"] == "backdrop" and background["bgr555"] == 0x1625
    saved = background["main"]["palette"]
    assert saved["low"]["prg_offset"] == 0x420 and saved["low"]["sram_writes"] == 1
    assert saved["high"]["prg_offset"] == 0x421 and saved["high"]["wram_writes"] == 1
    obj = mixed["main"]
    assert obj["layer"] == "obj" and obj["oam_index"] == 86 and obj["shift"] == 7
    if "display_writers" in pixels:
        assert "display_writers" not in border and "main_obj" not in blank["display_writers"]
        for p in (mixed, untouched):
            sprite = p["display_writers"]["main_obj"]
            assert sprite["index"] == p["main"]["oam_index"]
            for byte in sprite["oam"].values():
                w = byte["writer"]
                assert w["kind"] == "power_on" and w["memory_type"] == "snesSpriteRam"
                assert w["byte_in_draw"] == byte["offset"] % 4
    assert [(r["offset"], r["low"]["prg_offset"], r["high"]["prg_offset"]) for r in obj["chr"]] == [
        (0, 0x422, 0x401),
        (16, 0x410, 0x411),
    ]
    assert obj["palette"]["low"]["power_on"]["byte_offset"] == 488
    assert mixed["composition"]["input_origins"] == ["rom", "power_on"]
    assert untouched["main"]["layer"] == "obj" and untouched["composition"]["input_origins"] == ["power_on"]
    for args, reason in [
        (["2,256,10"], "outside 256x239"),
        (["2,10,239"], "outside 256x239"),
        (["3,10,10"], "outside the selection"),
        (["2,0,0", "--pixel", "2,0,0"], "duplicate output pixel"),
        (["2,0,0", "--frame", "1"], "outside the selection"),
    ]:
        lookup(*query, "--pixel", *args, fail=reason)
    # $400 and $422 hold the same byte. The final producer of the
    # displayed OBJ lane is the load from $422 before the block move.
    for offset, used in [("0x400", False), ("0x422", True)]:
        reverse = lookup(*query, "--pixel-prg-offset", offset)["result"]["pixels"]["prg_lookup"]
        assert bool(reverse["output_pixels"]) == used
        assert bool(reverse["first_example"]) == used
        if used:
            source = reverse["first_example"]["main"]
            assert source["layer"] == "obj" and source["chr"][0]["low"]["matched_prg_input"]
    lookup(*query, "--pixel-prg-offset", "0x8000", fail="outside the cartridge")
    return pixels["output_stream_sha256"]


def check_bank_bit(args, root, case, base, movie, *, fixture, capture, lookup):
    """Compare the predicted use of one map byte with two independent frozen images."""
    from functools import partial

    cli, _, _, original = base
    name = case + "-bank"
    variant = root / (name + ".sfc")
    display = partial(display_probe, case, change_bank=True)
    fixture(variant, palette_copy="sram-mvn", power_on=True, display=display)
    # The fixture regenerates the SNES checksum after editing the map.
    pairs = zip(original.read_bytes(), variant.read_bytes(), strict=True)
    changes = [
        (i, old ^ new) for i, (old, new) in enumerate(pairs) if not 0x7FDC <= i < 0x7FE0 and old != new
    ]
    assert changes == [(0xC95, 4)]
    bundle, manifest, rec = capture(args, root / name, variant, 3, movie)
    before = json.loads((base[1] / "manifest.json").read_bytes())
    assert before["runtime"]["launch_id"] != manifest["runtime"]["launch_id"]
    assert before["runtime"]["runtime_components_sha256"] == manifest["runtime"]["runtime_components_sha256"]

    expected = {(x, y) for x in range(80, 88) for y in range(150, 158)} if case == "front" else set()
    screens = []
    for cmd in (base, (cli, bundle, rec["manifest_sha256"], variant)):
        query = lookup(*cmd, "--frame", "3", "--pixel-prg-offset", "0xc95")
        verified = query["result"]["pixels"]
        uses = verified["prg_lookup"]
        assert uses["output_pixels"] == uses["selected_main_pairs"] == len(expected)
        assert uses["selected_sub_pairs"] == 0
        if expected:
            assert uses["first"] == dict(frame=3, x=80, y=150)
            assert uses["last"] == dict(frame=3, x=87, y=157)
            tile = uses["first_example"]["main"]
            assert tile["map"]["high"]["matched_prg_input"]
            assert tile["palette"]["offset"] == (2 if cmd == base else 10)
        else:
            assert uses["first_example"] is None
        path = cmd[1]
        fence = last_fence(path)
        assert fence["output_width"] == 256 and not fence["output_overscan"]
        image = verify_screenshot(path.parent / "final.png", fence, verified["last_selected_frame"])
        screens.append(struct.iter_unpack("<H", image))
    changed = set()
    for i, ((old,), (new,)) in enumerate(zip(*screens, strict=True)):
        if old != new:
            assert (old, new) == (0x119C, 0x0F8C)
            changed.add((i % 256, i // 256))
    assert changed == expected
    return len(changed)


def check_pixels(args, root, rom, movie, record, *, fixture, capture, lookup):
    from functools import partial

    cli = args.bin / "emucap"
    query = (cli, Path(record["bundle_path"]), record["manifest_sha256"], rom)
    out = {"obj": check_obj_paths(lookup, query)}
    # Same ROM and native rows, independent launch with the previous class set.
    power = "snes_ppu_lineage_power_block"
    bundle, _, previous = capture(args, root / "power", rom, args.frames, movie, block=power)
    old = (cli, bundle, previous["manifest_sha256"], rom)
    lookup(*old, "--pixel", "2,10,10", fail="--pixel requires a SNES pixel recording")
    lookup(*old, "--pixel-prg-offset", "0x400", fail="--pixel-prg-offset requires a SNES pixel recording")
    a, b = lookup(*old), lookup(*query)
    del b["result"]["pixels"]
    if args.block == display.BLOCK:
        b["terminal_snapshots"] = [s for s in b["terminal_snapshots"] if s["memory_type"] != "snesSpriteRam"]
    for key in ("opening", "closing", "native_rows_sha256", "terminal_snapshots", "result"):
        assert a[key] == b[key]
    movie = root / "display.movie"
    movie.write_bytes(b"0:\n1:\n2:\n")
    for case in (
        "front",
        "behind",
        "half",
        "window",
        "mosaic",
        "direct",
        "mode7",
        "wide",
        "mode2",
        "mode4",
        "mode6",
        "pseudo",
        "overscan",
        "interlaced",
        "partial",
    ):
        guest = root / (case + ".sfc")
        probe = partial(display_probe, "half" if case == "partial" else case)
        fixture(guest, palette_copy="sram-mvn", power_on=True, display=probe, midline=case == "partial")
        if case == "interlaced":
            try:
                capture(args, root / case, guest, 3, movie)
            except RuntimeError as error:
                assert "incomplete or interlaced SNES pixel output" in str(error), error
                assert not (root / case / "record.json").exists()
                out["rejected"].append("interlaced")
                continue
            raise AssertionError("accepted interlaced output as a progressive frame")
        bundle, _, current = capture(args, root / case, guest, 3, movie)
        cmd = (cli, bundle, current["manifest_sha256"], guest)
        if case == "partial":
            # During forced blank no fetch filled this particular BG2 map latch.
            lookup(*cmd, "--frame", "3", fail="selected BgMap has no fetch")
            out["rejected"].append("missing_map_latch")
            continue
        receipt = lookup(
            *cmd, "--pixel", "3,83,155", "--pixel", "3,28,155", "--pixel", "3,29,155", "--pixel", "3,0,155"
        )
        pixels = receipt["result"]["pixels"]
        inside, outside, adjacent, left = pixels["examples"]
        if args.block == display.BLOCK:
            for p in pixels["examples"]:
                assert "display_writers" in p
                assert ("previous_display_writers" in p) == ("previous_gate" in p)
        main = inside["main"]
        out[case] = inside["output_sha256"]
        if case in ("front", "behind", "half", "window"):
            offset = "0xc94" if case in ("front", "behind") else "0x60a"
            reverse = lookup(*cmd, "--pixel-prg-offset", offset, "--frame", "3")["result"]["pixels"][
                "prg_lookup"
            ]
            if case == "front":
                assert reverse["output_pixels"] == 64
                assert reverse["first"] == dict(frame=3, x=80, y=150)
                assert reverse["last"] == dict(frame=3, x=87, y=157)
                assert reverse["first_example"]["main"]["map"]["low"]["matched_prg_input"]
            elif case == "behind":
                assert reverse["output_pixels"] == 0 and reverse["first"] is None
            elif case == "half":
                # Both sources read the same planar word. Count each result once.
                assert (
                    reverse["primary_pixels"]
                    == reverse["operand_pixels"]
                    == reverse["output_pixels"]
                    == 28 * 256
                )
            else:
                assert reverse["selected_main_pairs"] == 28 * 256
                assert reverse["output_pixels"] == 28 * 192
        if case in ("front", "behind"):
            front = case == "front"
            assert main["layer"] == ("bg1" if front else "bg2") and main["priority"] == (11 if front else 10)
            assert main["map"]["low"]["prg_offset"] == (0xC94 if front else 0x1494)
            assert main["chr"][0]["low"]["prg_offset"] == 0x60A
            assert main["palette"]["offset"] == (2 if front else 66) and inside["bgr555"] == 0x119C
            assert main["palette"]["low"]["prg_offset"] != inside["sub"]["palette"]["low"]["prg_offset"]
            out[case + "_changed_pixels"] = check_bank_bit(
                args, root, case, cmd, movie, fixture=fixture, capture=capture, lookup=lookup
            )
            if front:
                out["rejected"] = corrupt_pixels(cli, bundle, guest, lookup)
        elif case == "half":
            assert inside["bgr555"] == 0xD32 and inside["sub"]["bgr555"] == 0x08C8
            assert inside["composition"]["half_applied"] and inside["composition"]["color_inputs"] == [
                "main",
                "sub",
            ]
        elif case == "window":
            assert inside["composition"]["clipped"] and inside["bgr555"] == 0
            assert outside["bgr555"] == 0x8D and outside["composition"]["operand"] == "fixed"
            assert outside["registers"]["subtract"] and outside["registers"]["brightness"] == 9
        elif case == "mosaic":
            assert main["source_x"] == 80 and main["shift"] == 0 and inside["registers"]["mosaic_size"] == 4
            assert outside["main"] == adjacent["main"]
        elif case == "mode2":
            assert inside["registers"]["mode"] == 2 and len(main["chr"]) == 2
            assert main["layer"] == "bg1" and inside["bgr555"] == 0x119C
        elif case in ("direct", "mode4"):
            assert inside["registers"]["mode"] == (3 if case == "direct" else 4)
            assert main["direct_color"] and "palette" not in main and len(main["chr"]) == 4
            assert main["color_index"] == 0x61 and inside["bgr555"] == 0x3246
        elif case == "mode7":
            assert main["map"]["offset"] == 0 and main["chr"][0]["offset"] == 1
            assert "high" not in main["map"] and main["palette"]["offset"] == 2
        elif case == "overscan":
            top, stripe, bottom = lookup(
                *cmd, "--pixel", "3,0,0", "--pixel", "3,0,7", "--pixel", "3,255,238"
            )["result"]["pixels"]["examples"]
            assert [p["scanline"] for p in (top, stripe, bottom)] == [1, 8, 239]
            assert [p["bgr555"] for p in (top, stripe, bottom)] == [0x1F, 0x119C, 0x1F]
            assert pixels["last_selected_frame"]["overscan"]
        elif case == "pseudo":
            assert inside["registers"]["mode"] == 0 and inside["width"] == 512
            assert outside["sub"]["layer"] == "bg2" and outside["composition"]["primary"] == "sub"
            assert outside["composition"]["operand"] == "previous_main"
            assert (
                adjacent["composition"]["primary"] == "main" and adjacent["composition"]["operand"] == "sub"
            )
            assert outside["bgr555"] == adjacent["bgr555"] == 0xD32
        else:
            assert case in ("wide", "mode6") and inside["registers"]["mode"] == (5 if case == "wide" else 6)
            assert inside["width"] == 512 and inside["height"] == 478
            assert adjacent["composition"]["operand"] == "sub" and adjacent["main"]["color_index"] == 2
            assert outside["composition"]["operand"] == "previous_main" and outside["sub"]["color_index"] == 1
            assert outside["previous_main"]["bgr555"] == 0x1F
            assert outside["bgr555"] == adjacent["bgr555"] == 0x8DD
            assert left["composition"]["operand"] == "left_edge_zero" and left["bgr555"] == 0x8CE
    assert out["front"] == out["behind"]
    return out
