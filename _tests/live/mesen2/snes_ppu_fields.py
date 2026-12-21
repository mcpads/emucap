"""Interlaced SNES guest, independent framebuffer checks and seam controls."""

import hashlib
import json
import struct
import zlib
from pathlib import Path
from functools import partial

from recording_archive import digest

BLOCK = "snes_ppu_lineage_field_block"
FENCE = "snes_ppu_lineage_field_fence"
OUTPUT = "snes_ppu_field_output_block"
LATCH = ("field_odd", "field_copy", "field_start", "field_latch_rows", "field_base_sha256")


def guest(path, fixture, case):
    from snes_display_writers import sprite
    from snes_ppu_pixels import display_probe

    obj = case in ("sprite", "flip", "obj", "same", "off", "mixed", "unknown", "cycle")

    def display(rom, write, transfer):
        if obj:
            sprite(rom, write, transfer, replace=True)
            if case == "cycle":
                # Hide the other 127 sprites even when overscan includes line 230.
                rom[0x2004:0x2200:4] = bytes([80]) * 127
                rom[0x2200:0x2220] = b"\x54" + b"\x55" * 31
            if case == "flip":
                rom[0x2003] |= 0x80
        else:
            display_probe(case, rom, write, transfer)
        # Use the selected source directly in both wide lanes.
        write(0x2121, 0)
        write(0x2122, 0)
        write(0x2122, 0)
        write(0x2131, 0)
        write(0x2130, 0)
        return 15

    def sequence(code, write):
        # Each new field starts from a known switch in vblank. Keep
        # identical colors on purpose in one run. Color is not identity.
        end_blank = bytes((0x2C, 0x12, 0x42, 0x30, 0xFB))
        begin_blank = bytes((0x2C, 0x12, 0x42, 0x10, 0xFB))
        if case == "cycle":
            from snes_ppu_field_cycle import program

            program(code, write, end_blank, begin_blank)
            return
        initial = 2 if case in ("obj", "unknown") else 3 if obj else 1
        write(0x2133, initial)
        for i, brightness in enumerate((7, 11, 5), 4):
            code.extend(end_blank + begin_blank)
            mode = initial
            if case == "off" and i >= 5:
                mode = 0
            if case == "mode6" and i == 4:
                mode |= 4
            write(0x2133, mode)
            write(0x2100, 15 if case == "same" else brightness)
            # A late switch after drawing into both progressive buffers
            # has no witnessed seed for the opposite parity.
            if (case == "mixed" and i == 4) or (case == "unknown" and i == 5):
                code.extend(end_blank)
                code.extend((0xC2, 0x10, 0xA2, 0, 0x09, 0xCA, 0xD0, 0xFD, 0xE2, 0x10))
                write(0x2133, 2 if case == "mixed" else 3)

    fixture(path, power_on=True, palette_copy="sram-mvn", display=display, after_blank=sequence)


def fences(bundle):
    with (bundle / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            if b'"field_odd"' in line:
                event = json.loads(line)
                assert event["class"] == FENCE
                if event["payload"]["closing"]:
                    yield event["frame"], event["payload"]


def resealed_controls(cli, bundle, cart, lookup):
    """Challenge the inner checks even where the substituted RGB would agree."""
    import tempfile
    import shutil
    from copy import deepcopy

    original = json.loads((bundle / "manifest.json").read_bytes())
    errors = {
        "opening": "invalid SNES field opening fence",
        "odd": "SNES field parity differs",
        "copy": "field copy differs from previous submission",
        "base": "field base differs",
        "start": "screen mode or overscan at field latch differs",
        "cut": "field latch outside display rows",
        "pair": "display mode, blanking, brightness or mosaic differs",
        "digest": "reconstructed SNES pixels differ",
    }
    for case, error in errors.items():
        manifest = deepcopy(original)
        (member,) = (m for m in manifest["members"] if m["role"] == "events")
        path = member["path"]
        events = [json.loads(line) for line in (bundle / path).read_bytes().splitlines()]
        i = next(
            i
            for i, e in enumerate(events)
            if e["class"] == FENCE and e["frame"] == 4 and e["payload"]["closing"]
        )
        end = events[i]["payload"]
        assert end["field_copy"] and end["field_start"]
        if case == "opening":
            (begin,) = (
                e["payload"]
                for e in events
                if e["class"] == FENCE and e["frame"] == 4 and not e["payload"]["closing"]
            )
            begin["field_odd"] = 1
        elif case in ("odd", "copy", "start"):
            end["field_" + case] ^= 1
        elif case == "cut":
            end["field_latch_rows"] = end["display_rows"] + 1
        elif case in ("base", "digest"):
            end["field_base_sha256" if case == "base" else "output_sha256"] = "0" * 64
        else:
            start = next(j for j, e in enumerate(events) if e["frame"] == 4 and e["class"] == OUTPUT)
            data = b"".join(bytes.fromhex(e["payload"]["data"]) for e in events[start:i])
            n = end["pixel_bytes"]
            raw = bytearray(zlib.decompress(data[:n]))
            assert raw[75] & 16
            raw[75] ^= 16  # Black background at x=0. Neither field's color changes.
            changed = zlib.compress(raw, 1)
            end.update(pixel_bytes=len(changed), pixels_sha256=hashlib.sha256(changed).hexdigest())
            changed += data[n:]
            chunks = [
                dict(events[start], payload=dict(offset=j, data=changed[j : j + 8192].hex()))
                for j in range(0, len(changed), 8192)
            ]
            events[start:i] = chunks
            (terminal,) = (e for e in manifest["terminal"]["event_classes"] if e["id"] == OUTPUT)
            terminal["observed"] = sum(e["class"] == OUTPUT for e in events)
        encoded = b"".join(
            json.dumps(dict(e, sequence=j), separators=(",", ":")).encode() + b"\n"
            for j, e in enumerate(events)
        )
        with tempfile.TemporaryDirectory(dir=bundle.parent) as tmp:
            dest = Path(tmp) / bundle.name
            shutil.copytree(bundle, dest)
            (dest / path).write_bytes(encoded)
            member.update(records=len(events), bytes=len(encoded), sha256=digest(dest / path))
            manifest["counters"].update(events=len(events), bytes=len(encoded))
            (dest / "manifest.json").write_text(json.dumps(manifest))
            # The corruption is deliberately outside the selected frame.
            lookup(cli, dest, digest(dest / "manifest.json"), cart, "--frame", "1", fail=error)
    return sorted(errors)


def brightness(rgb, level):
    return sum((((rgb >> shift) & 31) * level // 15) << shift for shift in (0, 5, 10))


def expected_pixels(case, frame, odd):
    """Predict complete native BGR555 output from the cartridge, with no emulator reads."""
    level = {3: 15, 4: 7, 5: 11}
    if case == "same":
        level[4] = 15
    narrow = case == "obj" or (case == "off" and frame == 5)
    width = 256 if narrow else 512
    overscan = case == "mode6" and frame == 4
    output = bytearray(2 * width * (239 if narrow else 478))
    wide = case in ("wide", "mode6")

    def draw(y, source):
        row = bytearray(2 * width)
        if not source:
            return row
        if wide:
            even = brightness(0x119C, level[source])
            main = brightness(0x001F, level[source])
            return struct.pack("<HH", even, main) * 256
        length = 8 if case == "off" and frame == 5 else 4
        if 149 <= y < 149 + length:
            x = 80 if narrow else 160
            n = 8 if narrow else 16
            row[2 * x : 2 * (x + n)] = struct.pack("<H", brightness(31, level[source])) * n
        return row

    top = 0 if overscan else 7
    for y in range(239 if overscan else 224):
        if narrow:
            pos = (y + top) * width * 2
            output[pos : pos + width * 2] = draw(y, frame)
        else:
            for parity in (0, 1):
                current = parity == odd
                source = frame if current or (frame == 4 and case == "mixed" and y >= 149) else frame - 1
                if source < 3 or (not current and overscan and not 7 <= y < 231):
                    source = 0
                pos = ((y + top) * 2 + parity) * width * 2
                output[pos : pos + width * 2] = draw(y, source)
    return output


def refused(args, root, fixture, capture):
    """A legacy profile cannot claim interlace. A stale nonzero buffer has no seed."""
    import snes_display_writers as display

    bad = root / "unknown.sfc"
    guest(bad, fixture, "unknown")
    movie = root / "negative.movie"
    results = {}
    for name, block, cart, frames, error in (
        (
            "pixels",
            "snes_ppu_lineage_pixel_block",
            root / "sprite.sfc",
            4,
            "incomplete or interlaced SNES pixel output",
        ),
        ("writers", display.BLOCK, root / "sprite.sfc", 4, "incomplete or interlaced SNES pixel output"),
        ("unknown", BLOCK, bad, 5, "incomplete SNES field or unknown framebuffer origin"),
    ):
        target = root / ("refused-" + name)
        movie.write_text("".join(f"{i}:\n" for i in range(frames)))
        try:
            capture(args, target, cart, frames, movie, block=block)
        except RuntimeError as exc:
            assert error in str(exc), exc
            assert not (target / "record.json").exists() and not list(target.glob("capture-*/manifest.json"))
            assert json.loads((target / "stop.json").read_bytes())["stopped"]
            results[name] = error
            continue
        raise AssertionError(f"{name} admitted an unqualified interlaced output")
    return results


def options(case):
    points = {
        "obj": [(3, 80, 156), (4, 80, 156)],
        "off": [(5, 80, 156), (5, 80, 163)],
        "wide": [(4, x, y) for y in [312, 313] for x in [160, 161]],
        "mode6": [(4, 0, y) for y in [0, 1, 14, 15, 476, 477]],
        "mixed": [(4, 160, y) for y in [16, 17, 312, 313]],
    }.get(case, [(3, 160, 313), (4, 160, 312), (4, 160, 313), (4, 160, 320)])
    return [a for point in points for a in ("--pixel", ",".join(map(str, point)))]


def check_rows(case, report, bundle):
    p = report["result"]["pixels"]
    assert p["format"] == "mesen-snes-fields-bgr555-le-1"
    facts = list(fences(bundle))
    assert len(facts) == p["verified_frames"]
    previous = None
    for n, end in facts:
        assert end["field_odd"] == int(n % 2 == 0)
        if end["field_copy"]:
            assert previous and end["field_base_sha256"] == previous["output_sha256"]
        elif end["field_start"]:
            assert end["field_base_sha256"] == hashlib.sha256(bytes(512 * 478 * 2)).hexdigest()
        if n >= 3:
            expected = expected_pixels(case, n, end["field_odd"])
            assert hashlib.sha256(expected).hexdigest() == end["output_sha256"], (case, n)
        previous = end
    selected = p["selected"]
    layers = p["fields"]["selected"]
    assert sum(v for k, v in layers.items() if k.endswith("_pixels")) == selected["buffer_pixels"]
    assert layers["written_pixels"] + layers["retained_pixels"] == selected["active_pixels"]
    assert (
        sum(selected["primary_layers"].values())
        == sum(selected["operands"].values())
        == selected["active_pixels"]
    )
    assert layers["border_pixels"] + layers["carried_border_pixels"] == selected["padding_pixels"]
    assert p["fields"]["interlaced_frames"] == (0 if case == "obj" else 2)
    assert p["fields"]["mixed_frames"] == int(case == "mixed")
    assert layers["zero_seed_pixels"] == (0 if case == "obj" else 224 * 512)
    spots = p["examples"]
    for spot in spots:
        frame, x, y = (spot[k] for k in ("frame", "x", "y"))
        expected = expected_pixels(case, frame, frame % 2 == 0)
        offset = (y * spot["width"] + x) * 2
        assert spot["bgr555"] == struct.unpack_from("<H", expected, offset)[0]
        assert spot["output_sha256"] == facts[frame - 1][1]["output_sha256"]
        source = spot["field_source"]
        if source["kind"] in ("previous_field", "previous_border"):
            assert (
                source["frame"] == frame - 1
                and source["output_sha256"] == facts[frame - 2][1]["output_sha256"]
            )
        if source["kind"] in ("zero_seed", "previous_border"):
            assert spot["bgr555"] == 0 and "display_writers" not in spot and "main" not in spot
            continue
        assert not spot["padding"]
        reg = spot["display_writers"]["registers"]
        assert reg["2100"]["writer"]["service"]["frame"] == source["frame"] - 1
        assert reg["2100"]["value"] == spot["registers"]["brightness"]
        assert source["interlaced_pair"] == bool(reg["2133"]["value"] & 1)
    if case == "mode6":
        assert layers["carried_border_pixels"] == 15 * 512
        assert [pt["field_source"]["kind"] for pt in spots] == [
            "previous_border",
            "current",
            "previous_field",
            "current",
            "previous_border",
            "current",
        ]
        assert spots[2]["scanline"] == 1 and spots[3]["scanline"] == 8
        assert spots[3]["registers"]["mode"] == 6
    elif case == "wide":
        for i, pt in enumerate(spots):
            assert pt["registers"]["mode"] == 5
            assert pt["composition"]["primary"] == ("main" if i % 2 else "sub")
            assert pt["main"]["chr"][0]["low"]["prg_offset"] == 0x608 + 2 * (i // 2)
    elif case == "off":
        assert p["last_selected_frame"]["field"]["copied"]
        assert not p["last_selected_frame"]["field"]["interlaced"]
        assert all(pt["width"] == 256 and pt["field_source"]["kind"] == "current" for pt in spots)
        assert "obj_interlace" not in spots[0]["display_writers"]["main_obj"]
    elif case == "mixed":
        assert [pt["field_source"]["kind"] for pt in spots] == [
            "previous_field",
            "current",
            "current",
            "current",
        ]
        assert [pt["field_source"]["interlaced_pair"] for pt in spots] == [True, True, False, False]
        writer = spots[2]["display_writers"]["registers"]["2133"]["writer"]
        cut = writer["service"]["pairs_drawn"]
        assert 0 < cut < 224 * 256 and cut % 256
        assert p["last_selected_frame"]["field"]["coverage"]["retained_pixels"] == 2 * cut
    else:
        if case != "obj":
            assert spots[0]["field_source"] == {"kind": "zero_seed", "frame": None}
            assert spots[1]["field_source"]["kind"] == "previous_field"
            assert spots[2]["field_source"]["kind"] == "current"
            assert spots[3]["bgr555"] == 0
            spots = spots[1:3]
        for parity, pt in enumerate(spots):
            writers = pt["display_writers"]
            sprite = writers["main_obj"]
            assert sprite == writers["sub_obj"]
            assert sprite["obj_interlace"] == {"odd": bool(parity), "vertical_gap": parity}
            assert sprite["setini_at_attributes"]["value"] == (2 if case == "obj" else 3)
            row = 7 - parity if case == "flip" else parity
            assert sprite["chr_byte_offset"] == 0x4000 + 2 * row
            assert pt["main"]["chr"][0]["low"]["prg_offset"] == 0x2300 + 2 * row
            assert pt["main"]["chr"][0]["first_use"]["frame"] == 3 + parity
            assert pt["bgr555"] == (31 if case == "same" or not parity else 14)
        if case == "same":
            assert spots[0]["bgr555"] == spots[1]["bgr555"]
            assert (
                spots[0]["display_writers"]["registers"]["2100"]["writer"]
                != spots[1]["display_writers"]["registers"]["2100"]["writer"]
            )
    return dict(
        outputs=[end["output_sha256"] for _, end in facts],
        fields=p["fields"],
        buffer_pixels=selected["buffer_pixels"],
    )


def reverse_checks(read):
    singles = {}
    for offset, frame, y in [(0x2300, 3, 312), (0x2302, 4, 313)]:
        result = read("--frame", "4", "--pixel-prg-offset", hex(offset))
        matches = result["result"]["pixels"]["prg_lookup"]
        assert matches["frames"] == 1 and matches["output_pixels"] == matches["primary_pixels"] == 16
        assert matches["selected_main_pairs"] == matches["selected_sub_pairs"] == (8 if frame == 4 else 0)
        assert matches["first"] == dict(frame=4, x=160, y=y) and matches["last"] == dict(frame=4, x=175, y=y)
        pt = matches["first_example"]
        assert pt["field_source"]["frame"] == frame
        for side in ("main", "sub"):
            byte = pt[side]["chr"][0]["low"]
            assert byte["matched_prg_input"] and byte["prg_offset"] == offset
        explicit = read("--frame", "4", "--pixel-prg-offset", hex(offset), "--pixel", f"4,160,{y}")
        explicit = explicit["result"]["pixels"]
        assert explicit["examples"] == [pt] and explicit["prg_lookup"] == matches
        singles[offset] = matches
    # Request in reverse order, including both lanes of one retained word.
    offsets = [0x2302, 0x2301, 0x2300, 0x32]
    args = [item for n in offsets for item in ("--pixel-prg-offset", hex(n))]
    batch = read("--frame", "4", *args)
    assert batch["query"]["pixel_prg_offsets"] == offsets
    rows = batch["result"]["pixels"]["prg_lookups"]
    assert [r["prg_offset"] for r in rows] == offsets
    assert rows[0] == singles[0x2302] and rows[2] == singles[0x2300]
    assert rows[1]["first"] == rows[2]["first"] and rows[1]["output_pixels"] == 16
    assert rows[3]["output_pixels"] == 0 and rows[3]["first_example"] is None
    explicit = read("--frame", "4", *args, "--pixel", "4,160,312")["result"]["pixels"]
    assert explicit["prg_lookups"] == rows
    word = explicit["examples"][0]["main"]["chr"][0]
    assert word["low"]["matched_prg_inputs"] == [0x2300]
    assert word["high"]["matched_prg_inputs"] == [0x2301]
    return len(singles)


def check(args, root, fixture, capture, lookup, record_campaign, query):
    from copy import copy
    from snes_ppu_pixels import last_fence, verify_screenshot
    from recording_archive import archive_round_trip
    from snes_ppu_campaigns import archive_controls, compare_controls

    cli = args.bin / "emucap"
    out = {}
    for name in ("sprite", "same", "flip", "obj", "wide", "mode6", "mixed", "off"):
        cart = root / (name + ".sfc")
        guest(cart, fixture, name)
        n = 5 if name == "off" else 4
        movie = root / (name + ".movie")
        movie.write_text("".join(f"{i}:\n" for i in range(n)))
        folder = root / name
        bundle, m, record = capture(args, folder, cart, n, movie)
        read = partial(lookup, cli, bundle, record["manifest_sha256"], cart)
        opts = options(name)
        report = read(*opts)
        out[name] = check_rows(name, report, bundle)
        out[name]["manifest_sha256"] = record["manifest_sha256"]
        out[name]["content_sha256"] = digest(cart)
        out[name]["png_sha256"] = digest(folder / "final.png")
        (folder / "examples.json").write_text(json.dumps(report, indent=2))
        if name == "same":
            out["resealed"] = resealed_controls(cli, bundle, cart, lookup)
        if name != "sprite":
            continue
        dest, packed = archive_round_trip(cli, folder, bundle, m, record)
        assert lookup(cli, dest, record["manifest_sha256"], cart, *opts) == report
        out["restored"] = packed["archive_sha256"]
        out["single_reverse"] = reverse_checks(read)

        # Frame 3 supplies even rows to frame 4 across the window seam.
        split = copy(args)
        split.frames = n
        split.window = 3
        seam = root / "seam"
        seam.mkdir(mode=0o700)
        index, end, manifest = record_campaign(split, seam, cart, movie)
        assert m["runtime"]["launch_id"] != manifest["runtime"]["launch_id"]
        assert m["runtime"]["runtime_components_sha256"] == manifest["runtime"]["runtime_components_sha256"]
        assert manifest["scope"]["f_start"] == 4

        def joined(*params):
            return query(
                [
                    cli,
                    "lookup-snes-ppu-lineage-campaign",
                    index,
                    "--rom",
                    cart,
                    "--movie-sha256",
                    digest(movie),
                    *params,
                ]
            )

        linked = joined(*opts)
        for k in (
            "media_sha256",
            "opening",
            "closing",
            "native_rows_sha256",
            "renderer_reads",
            "terminal_snapshots",
            "result",
        ):
            assert linked[k] == report[k], k
        assert linked["windows"] == 2
        (seam / "examples.json").write_text(json.dumps(linked, indent=2))
        verify_screenshot(seam / "run/final.png", last_fence(end))
        assert digest(seam / "run/final.png") == digest(folder / "final.png")
        out["seam_reverse"] = reverse_checks(joined)
        out["chain_sha256"] = linked["manifest_chain_sha256"]
        lookup(
            cli,
            end,
            digest(end / "manifest.json"),
            cart,
            fail="display writers require a continuous campaign",
        )
    out["comparisons"] = compare_controls(cli, root, query)
    out["campaign_archive"] = archive_controls(cli, root, query)
    out["refused"] = refused(args, root, fixture, capture)
    return out
