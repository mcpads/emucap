"""Verify display stores with equal-value rewrites, mixed OAM owners and sealed counterexamples."""

from collections import Counter
from functools import partial
import hashlib
import json
from pathlib import Path
import shutil
import struct
import tempfile
import zlib

from recording_archive import digest

BLOCK = "snes_ppu_lineage_display_block"
FENCE = "snes_ppu_lineage_display_fence"
OUTPUT = "snes_ppu_display_output_block"
ROW = struct.Struct("<QQIIIII4B")


class TransferSources:
    """Stream RAM writes in service order, independently of the reader's reverse lookup."""

    NATIVE = struct.Struct("<QQIIIHBB")

    def __init__(self, rom):
        self.rom = rom
        self.ram = {}
        self.enables = {0x420B: 0, 0x420C: 0}
        self.pending = None
        self.stores = Counter()
        self.sources = {"dma": Counter(), "hdma": Counter()}
        self.channels = {"dma": Counter(), "hdma": Counter()}
        self.ports = {"dma": Counter(), "hdma": Counter()}
        self.max_age = Counter()

    def frame(self, frame, opening, closing, raw, packed):
        # Use cuts within this frame. A subsequent store, even one of the
        # same value, must never supply a previous transfer.
        writes = iter((i, k) for i, k in enumerate(raw[30::32]) if k in (4, 18))
        index, kind = next(writes, (len(raw), None))

        def advance(cut):
            nonlocal index, kind
            while index < cut:
                t, _, bus, off, _, value, _, _ = self.NATIVE.unpack_from(raw, index * self.NATIVE.size)
                actor = bus >> 24
                owner = "transfer" if actor >= 0x80 else "other" if actor == 0x7F else "cpu"
                self.ram[2 if kind == 4 else 3, off] = frame, t, value, owner
                index, kind = next(writes, (len(raw), None))

        side = zlib.decompress(packed[closing["pixel_bytes"] :])
        rows = ROW.iter_unpack(side[: closing["display_rows"] * ROW.size])
        for i, (tick, _, cut, _, a, b, offset, event, actor, value, aux) in enumerate(rows):
            if i == opening["display_startup_rows"] and i:
                self.enables = {0x420B: 0, 0x420C: 0}
            if event == 2:
                assert not self.pending
                advance(cut)
                age = None
                source = ("unmapped", "rom", "wram", "sram")[aux]
                if aux == 1:
                    assert self.rom[offset] == value
                if aux in (2, 3):
                    prior = self.ram.get((aux, offset))
                    if prior is None:
                        source += "_before_window"
                    else:
                        earlier, service, byte, writer = prior
                        assert byte == value and service <= tick
                        source += "_" + writer
                        age = frame - earlier
                self.pending = (tick, b, actor, value, source, age)
            if event != 1:
                continue
            if actor == 0:
                self.stores[f"{aux:02X}"] += 1
                port = a & 65535
                if port in self.enables:
                    self.enables[port] = value
                continue
            start, port, channel, original, source, age = self.pending
            assert (start + 4, port, channel, original) == (tick, a, actor, value)
            mode, enable = ("hdma", 0x420C) if actor & 0x40 else ("dma", 0x420B)
            assert self.enables[enable] & (1 << (actor & 7))
            self.sources[mode][source] += 1
            self.channels[mode][actor & 7] += 1
            self.ports[mode][f"{port:04X}"] += 1
            if age is not None:
                self.max_age[mode] = max(age, self.max_age[mode])
            self.pending = None
        if opening["display_startup_rows"] == closing["display_rows"] > 0:
            self.enables = {0x420B: 0, 0x420C: 0}
        advance(len(raw) // self.NATIVE.size)

    def summary(self, verified):
        assert self.stores.total() == verified["cpu_writes"]
        for mode, counts in self.sources.items():
            assert counts.total() == self.channels[mode].total() == verified[mode + "_writes"]
        return dict(
            cpu_opcodes=self.stores,
            sources=self.sources,
            channels=self.channels,
            ports=self.ports,
            oldest_ram_write_frames=self.max_age,
            pending_read=self.pending is not None,
        )


def sprite(rom, write, transfer, *, replace, data_x=80, cpu_x=80, main=16, sub=16):
    """Load OAM from a WRAM copy, optionally overwriting X and Y by CPU."""
    for port, value in [(0x2101, 1), (0x2102, 0), (0x2103, 0)]:
        write(port, value)
    rom[0x2000:0x2220] = bytes((0, 230, 0, 0)) * 128 + bytes(32)
    rom[0x2000:0x2004] = bytes((data_x, 149, 0, 0x38))
    for port, value in [(0x2181, 0), (0x2182, 0x14), (0x2183, 0)]:
        write(port, value)
    transfer(0x2180, 0, 0xA000, 544)
    transfer(0x2104, 0, 0x7E1400, 544)
    # Invalidate both an old value and an old, equal-valued WRAM writer.
    write(0x1402, 0xA5)
    write(0x1403, 0x38)
    for port, value in [(0x2115, 0x80), (0x2116, 0), (0x2117, 0x20)]:
        write(port, value)
    rom[0x2300:0x2320] = b"\xff\0" * 8 + bytes(16)
    transfer(0x2118, 1, 0xA300, 32)
    for port, value in [(0x2121, 193), (0x2122, 0x1F), (0x2122, 0), (0x2102, 0), (0x2103, 0)]:
        write(port, value)
    # Same instruction widths and timing. In the control use scratch WRAM.
    for value in (cpu_x, 149):
        write(0x2104 if replace else 0x1700, value)
    # Each component has its own last writer. Enable OBJ on both screens.
    for value in (0x21, 0x42, 0x83):
        write(0x2132, value)
    write(0x2130, 0)
    write(0x2131, 0x10)
    write(0x212C, main)
    write(0x212D, sub)
    return 15


def check_sprite(point, replace, rom):
    display = point["display_writers"]
    obj = display["main_obj"]
    assert obj == display["sub_obj"]
    assert (obj["index"], obj["x"], obj["y"], obj["width"], obj["height"]) == (0, 80, 149, 8, 8)
    assert obj["chr_byte_offset"] == 0x4000
    assert obj["position_fetch"]["display_row"] < obj["attribute_fetch"]["display_row"]
    assert obj["fetch_scanline"] == 149
    oam = obj["oam"]
    for name, offset in zip(("x", "y", "tile", "attributes", "high"), (0, 1, 2, 3, 512), strict=True):
        byte = oam[name]
        assert byte["offset"] == offset and byte["value"] == rom[0x2000 + offset]
        writer = byte["writer"]
        if replace and offset < 2:
            assert writer["kind"] == "cpu" and writer["bus_address"] == 0x2104
            assert writer["opcode"] == 0x8D and writer["lane"] == 0
            at = writer["file_offset"]
            assert rom[at : at + 3] == b"\x8d\x04\x21"
            continue
        assert writer["kind"] == "dma" and writer["channel"] == 0
        src = writer["source"]
        assert src["memory_type"] == "snesWorkRam" and src["offset"] == 0x1400 + offset
        assert src["path"]["prg_offset"] == 0x2000 + offset
        assert src["path"]["steps"][-1]["kind"] == "wram_write"
        assert src["service"]["master"] + 4 == writer["service"]["master"]
        assert writer["enable"]["bus_address"] == 0x420B and writer["enable"]["value"] == 1
    assert oam["x"]["committed_by"] == oam["y"]["writer"]
    assert oam["tile"]["committed_by"] == oam["attributes"]["writer"]
    fixed = display["fixed_color"]
    assert fixed["bgr555"] == (1 | 2 << 5 | 3 << 10)
    parts = [fixed[k] for k in ("red", "green", "blue")]
    assert [w["value"] for w in parts] == [0x21, 0x42, 0x83]
    assert len({w["dispatch_ordinal"] for w in parts}) == 3
    assert display["registers"]["2132"]["writer"] == fixed["blue"]
    return obj


def corrupt_display(cli, bundle, rom, lookup):
    """Reseal all outer digests after altering one fact at a time."""
    manifest = json.loads((bundle / "manifest.json").read_bytes())
    (member,) = [m for m in manifest["members"] if m["role"] == "events"]
    (terminal,) = [c for c in manifest["terminal"]["event_classes"] if c["id"] == OUTPUT]
    path = member["path"]
    events = [json.loads(line) for line in (bundle / path).read_bytes().splitlines()]
    errors = {
        "opcode": "display cartridge mapping or byte differs",
        "cpu": "display writer disagrees with native dispatch",
        "value": "display store destination or register byte differs",
        "destination": "display store destination or register byte differs",
        "enable": "display DMA channel has no CPU enable",
        "source": "display DMA source differs from RAM",
        "dma": "display DMA source and sink differ",
        "cursor": "OAM write differs from programmed address",
        "cut": "display pair cut regressed",
        "links": "sprite link does not identify",
        "attributes": "tile or attributes differ from OAM",
        "position": "sprite position or size differs",
        "column": "selected sprite does not match",
        "counts": "OAM image or display counters differ",
        "oam": "OAM image or display counters differ",
        "trailing": "truncated, extra or oversized",
        "first_draw": "OAM draw interval differs",
        "terminal": "terminal snesSpriteRam differs",
    }
    for case, message in errors.items():
        with tempfile.TemporaryDirectory(dir=bundle.parent) as tmp:
            altered = Path(tmp) / bundle.name
            shutil.copytree(bundle, altered)
            frame = (
                3 if case in ("links", "attributes", "position", "column", "counts", "oam", "trailing") else 2
            )
            start = next(i for i, e in enumerate(events) if e["frame"] == frame and e["class"] == OUTPUT)
            end = next(i for i, e in enumerate(events[start:], start) if e["class"] == FENCE)
            closing = events[end]["payload"].copy()
            packed = b"".join(bytes.fromhex(e["payload"]["data"]) for e in events[start:end])
            pixels = packed[: closing["pixel_bytes"]]
            raw = bytearray(zlib.decompress(packed[len(pixels) :]))
            limit = closing["display_rows"] * ROW.size
            rows = list(ROW.iter_unpack(raw[:limit]))

            def find(kind, actor=None, addr=None):
                return next(
                    i
                    for i, r in enumerate(rows)
                    if r[7] == kind and (actor is None or r[8] == actor) and (addr is None or r[4] == addr)
                )

            if case in ("opcode", "cpu", "value", "destination", "cut"):
                i = find(1, 0, 0x2104)
                if case == "opcode":
                    raw[(i - 1) * ROW.size + 39] ^= 1
                    raw[i * ROW.size + 39] ^= 1
                elif case == "cpu":
                    raw[(i - 1) * ROW.size + 28] ^= 1
                elif case == "value":
                    raw[i * ROW.size + 38] ^= 1
                elif case == "destination":
                    raw[i * ROW.size + 24] ^= 1
                else:
                    struct.pack_into("<I", raw, i * ROW.size + 20, 0)
            if case in ("enable", "source"):
                i = find(2)
                raw[i * ROW.size + (37 if case == "enable" else 38)] ^= 1
            if case in ("cursor", "dma"):
                i = find(1, 128, 0x2104)
                raw[i * ROW.size + (32 if case == "cursor" else 38)] ^= 1
            if case == "links":
                struct.pack_into("<I", raw, limit, find(4) + 1)
            if case == "position":
                raw[find(4) * ROW.size + 32] ^= 1
            if case in ("attributes", "column"):
                raw[find(5) * ROW.size + (39 if case == "attributes" else 32)] ^= 1
            if case == "counts":
                closing["oam_commits"] += 1
            if case == "oam":
                closing["oam_sha256"] = "0" * 64
            if case == "first_draw":
                closing["power_draw_oam_end"] += 1
            side = zlib.compress(raw, 1)
            if case == "trailing":
                side += zlib.compress(b"")
            closing.update(display_bytes=len(side), display_sha256=hashlib.sha256(side).hexdigest())
            changed = pixels + side
            blocks = [
                dict(events[start], payload=dict(offset=i, data=changed[i : i + 8192].hex()))
                for i in range(0, len(changed), 8192)
            ]
            altered_events = (
                events[:start] + blocks + [dict(events[end], payload=closing)] + events[end + 1 :]
            )
            encoded = b"".join(
                json.dumps(dict(e, sequence=i), separators=(",", ":")).encode() + b"\n"
                for i, e in enumerate(altered_events)
            )
            (altered / path).write_bytes(encoded)
            terminal["observed"] = sum(e["class"] == OUTPUT for e in altered_events)
            member.update(records=len(altered_events), bytes=len(encoded), sha256=digest(altered / path))
            manifest["counters"].update(events=len(altered_events), bytes=len(encoded))
            if case == "terminal":
                (snap,) = [m for m in manifest["members"] if m["path"] == "snapshots/oam.bin"]
                target = altered / snap["path"]
                target.chmod(0o600)
                data = bytearray(target.read_bytes())
                data[2] ^= 1
                target.write_bytes(data)
                snap["sha256"] = digest(target)
            (altered / "manifest.json").write_text(json.dumps(manifest))
            lookup(cli, altered, digest(altered / "manifest.json"), rom, "--frame", "1", fail=message)
    return list(errors)


def line_colors(rom, write, transfer):
    # A different red component on each line, selected directly from PRG.
    rom[0x2500:0x2512] = bytes([0x90, *range(0x20, 0x30), 0])
    for i, value in enumerate((0, 0x32, 0, 0xA5, 0)):
        write(0x4320 + i, value)
    write(0x2132, 0xE1)
    write(0x420C, 4)
    return 15


def check_hdma(args, root, movie, fixture, capture, lookup):
    cart = root / "line-colors.sfc"
    fixture(cart, power_on=True, palette_copy="sram-mvn", display=line_colors, startup=(0x2132, 0xE2))
    bundle, _, record = capture(args, root / "line-colors", cart, 4, movie)
    points = [(1, 0), (2, 200), (3, 8), (3, 9), (3, 14), (3, 26), (4, 9)]
    request = [opt for f, y in points for opt in ("--pixel", f"{f},0,{y}")]
    data = lookup(args.bin / "emucap", bundle, record["manifest_sha256"], cart, *request)
    pixels = data["result"]["pixels"]
    stats = pixels["display_writers"]
    assert (stats["startup_rows"], stats["startup_writes"]) == (15, 5)
    assert stats["hdma_writes"] >= 32
    border, transition, *examples = pixels["examples"]
    assert border["padding"] and "display_writers" not in border
    # HDMA was enabled partway through the blanked frame. Before the
    # table reload this service used WRAM with no observed store.
    assert transition["composition"]["color_inputs"] == [] and transition["bgr555"] == 0
    early = transition["display_writers"]["registers"]["2132"]["writer"]
    assert (early["kind"], early["channel"], early["service"]["frame"]) == ("hdma", 2, 2)
    source = early["source"]
    assert source["memory_type"] == "snesWorkRam" and source["value"] == early["value"]
    path = source["path"]
    assert path["unresolved"] == "wram_before_window" and path["wram_writes"] == 0
    assert path["steps"] == [] and path["prg_offset"] is None and path["file_offset"] is None
    enable = None
    for (frame, y), point in zip(points[2:], examples, strict=True):
        # The last table value persists after channel termination.
        i = min(y - 7, 15)
        display = point["display_writers"]
        red = display["fixed_color"]["red"]
        assert red == display["registers"]["2132"]["writer"]
        assert (red["kind"], red["channel"], red["value"]) == ("hdma", 2, 0x20 + i)
        assert red["service"]["frame"] == frame and red["service"]["pairs_drawn"] == i * 256
        source = red["source"]
        assert source["memory_type"] == "snesPrgRom"
        assert source["path"]["prg_offset"] == source["offset"] == 0x2501 + i
        assert source["value"] == cart.read_bytes()[source["offset"]] == red["value"]
        assert source["service"]["master"] + 4 == red["service"]["master"]
        if enable is None:
            enable = red["enable"]
            assert (enable["bus_address"], enable["value"], enable["service"]["frame"]) == (0x420C, 4, 2)
        assert red["enable"] == enable
    assert early["enable"] == enable
    return dict(pin=record["manifest_sha256"], stats=stats, early_source=path["unresolved"])


def check_effects(args, root, movie, fixture, capture, lookup, case, point, original, data_offset):
    """Flip one bit at a time. Compare both selected screens and every frozen color."""
    from snes_ppu_pixels import last_fence, verify_screenshot

    def image(bundle):
        fence = last_fence(bundle)
        assert fence["output_width"] == 256 and not fence["output_overscan"]
        raw = verify_screenshot(bundle.parent / "final.png", fence)
        return [value for (value,) in struct.iter_unpack("<H", raw)]

    cart = (root / (case + ".sfc")).read_bytes()
    display = point["display_writers"]
    before = image(original)
    replace = case == "replaced"

    # In this fixture every CPU port store is preceded by LDA #imm8.
    def immediate(writer):
        i = writer["file_offset"]
        assert writer["kind"] == "cpu" and cart[i - 2 : i + 1] == bytes((0xA9, writer["value"], 0x8D))
        return i - 1

    tests = [("data_x", data_offset, 8, 80 if replace else 88, True, True)]
    if replace:
        tests += [
            ("cpu_x", immediate(display["main_obj"]["oam"]["x"]["writer"]), 8, 88, True, True),
            ("main", immediate(display["registers"]["212C"]["writer"]), 16, 80, False, True),
            ("sub", immediate(display["registers"]["212D"]["writer"]), 16, 80, True, False),
        ]
    results = {}
    for field, offset, mask, x, main, sub in tests:
        tag = case + "-" + field
        path = root / (tag + ".sfc")
        draw = partial(sprite, replace=replace, **{field: cart[offset] ^ mask})
        fixture(path, power_on=True, palette_copy="sram-mvn", display=draw)
        # The generator also updates the four checksum bytes.
        diff = [
            (i, a ^ b)
            for i, (a, b) in enumerate(zip(cart, path.read_bytes(), strict=True))
            if a != b and not 0x7FDC <= i < 0x7FE0
        ]
        assert diff == [(offset, mask)]
        bundle, manifest, rec = capture(args, root / tag, path, 4, movie)
        old = json.loads((original / "manifest.json").read_bytes())["runtime"]
        assert old["launch_id"] != manifest["runtime"]["launch_id"]
        assert old["runtime_components_sha256"] == manifest["runtime"]["runtime_components_sha256"]
        receipt = lookup(args.bin / "emucap", bundle, rec["manifest_sha256"], path, "--pixel", f"4,{x},156")
        pixels = receipt["result"]["pixels"]
        stats = pixels["display_writers"]
        (spot,) = pixels["examples"]
        for key, enabled in (("main", main), ("sub", sub)):
            assert stats[key + "_obj_pixels"] == 128 * enabled
            assert spot[key]["layer"] == ("obj" if enabled else "backdrop")
            if enabled:
                assert spot["display_writers"][key + "_obj"]["x"] == x
        # Color math uses the fixed color. Removing only the sub selection
        # must leave every output byte intact.
        after = image(bundle)

        def square(left):
            return {y * 256 + col for y in range(156, 164) for col in range(left, left + 8)}

        expected = square(80) ^ (square(x) if main else set())
        changed = {i for i, (a, b) in enumerate(zip(before, after, strict=True)) if a != b}
        assert changed == expected
        for i in changed:
            assert {before[i], after[i]} == {0x0C5F, 0x1625}
        results[field] = dict(pin=rec["manifest_sha256"], offset=offset, xor=mask, changed=len(changed))
    return results


def check_display(args, root, fixture, capture, lookup):
    cli = args.bin / "emucap"
    movie = root / "sprite.movie"
    movie.write_bytes(b"0:\n1:\n2:\n3:\n")
    out = {}
    for replace in (False, True):
        case = "replaced" if replace else "copied"
        cart = root / f"{case}.sfc"
        fixture(
            cart,
            power_on=True,
            palette_copy="sram-mvn",
            display=partial(sprite, replace=replace),
        )
        bundle, _, record = capture(args, root / case, cart, 4, movie)
        data = lookup(
            cli, bundle, record["manifest_sha256"], cart, "--pixel", "3,80,156", "--pixel", "4,80,156"
        )
        pixels = data["result"]["pixels"]
        stats = pixels["display_writers"]
        assert stats["main_obj_pixels"] == stats["sub_obj_pixels"] == 128
        assert stats["oam_commits"] == 544 + 2 * replace
        obj = [check_sprite(pt, replace, cart.read_bytes()) for pt in pixels["examples"]]
        assert obj[0]["oam"] == obj[1]["oam"]
        assert (bundle / "snapshots/wram.bin").read_bytes()[0x1402] == 0xA5
        out[case] = dict(
            pin=record["manifest_sha256"],
            output=pixels["output_stream_sha256"],
            oam=stats["last_oam_sha256"],
            writers=stats["display_stream_sha256"],
        )
        if not replace:
            data_offset = obj[-1]["oam"]["x"]["writer"]["source"]["path"]["prg_offset"]
        out[case]["effects"] = check_effects(
            args, root, movie, fixture, capture, lookup, case, pixels["examples"][-1], bundle, data_offset
        )
        if replace:
            out["rejected"] = corrupt_display(cli, bundle, cart, lookup)
    for k in ("oam", "output"):
        assert out["copied"][k] == out["replaced"][k]
    assert out["copied"]["writers"] != out["replaced"]["writers"]
    out["line_colors"] = check_hdma(args, root, movie, fixture, capture, lookup)
    return out
