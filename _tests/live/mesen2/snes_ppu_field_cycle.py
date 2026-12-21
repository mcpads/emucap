"""Repeated field handoffs, mid-line SETINI changes and a full buffer oracle."""

import hashlib
import json
import struct

from snes_ppu_fields import brightness, fences

# SETINI and INIDISP from frame three. Include overscan, OBJ interlace
# without screen interlace, pseudo-hires and a fresh zero surface.
STEPS = ((3, 15), (7, 7), (3, 11), (3, 5), (2, 13), (9, 9), (9, 4), (0, 11))


def program(code, write, end_blank, begin_blank):
    start = len(code)
    for step, (mode, level) in enumerate(STEPS):
        write(0x2133, mode)
        write(0x2100, level)
        code.extend(end_blank)
        if step == 3:
            # Leave interlace during an active line above the sprite.
            code.extend((0xC2, 0x10, 0xA2, 0, 0x09, 0xCA, 0xD0, 0xFD, 0xE2, 0x10))
            write(0x2133, 2)
        code.extend(begin_blank)
    code.extend(b"\x82" + struct.pack("<h", start - len(code) - 3))  # BRL


def predict():
    """Build the eight expected submissions without reading the trace."""
    empty = hashlib.sha256(b"").hexdigest()
    zero = hashlib.sha256(bytes(512 * 478 * 2)).hexdigest()
    previous = None
    for step, (mode, level) in enumerate(STEPS):
        interlace = bool(mode & 1)
        copied = bool(step and STEPS[step - 1][0] & 1)
        overscan = bool(mode & 4)
        scale = 2 if interlace else 1
        width = 256 * scale
        base = hashlib.sha256(previous).hexdigest() if copied else zero if interlace else empty
        output = bytearray(width * 239 * scale * 2)
        if copied and interlace:
            # The only non-black pixels are on the sprite. Preserve the
            # previous parity in place even when the active origin moves.
            for y in range(step % 2 ^ 1, 478, 2):
                start = y * 1024
                output[start : start + 1024] = previous[start : start + 1024]
        top = 149 if overscan else 156
        height = 4 if mode & 2 else 8
        color = struct.pack("<H", brightness(31, level)) * (8 * scale)
        for y in range(top, top + height):
            # After step three's switch, the progressive area replaces both lines.
            rows = (0, 1) if step == 3 else (step % scale,)
            for parity in rows:
                start = 2 * (width * (scale * y + parity) + 80 * scale)
                output[start : start + len(color)] = color
        previous = output
        yield (width, int(overscan), int(copied), base, hashlib.sha256(output).hexdigest())


def verify(index, frames):
    empty = hashlib.sha256(b"").hexdigest()
    initial = (256, 0, 0, empty, hashlib.sha256(bytes(256 * 239 * 2)).hexdigest())
    cycle = list(predict())
    stream = hashlib.sha256()
    n = 0
    for row in index.read_text().splitlines()[1:]:
        for frame, event in fences(index.parent / json.loads(row)["bundle_path"]):
            n += 1
            assert frame == n and event["field_odd"] == int(frame % 2 == 0)
            expected = initial if frame < 3 else cycle[(frame - 3) % len(cycle)]
            assert event["field_start"] == int(expected[0] == 512)
            actual = tuple(
                event[k]
                for k in (
                    "output_width",
                    "output_overscan",
                    "field_copy",
                    "field_base_sha256",
                    "output_sha256",
                )
            )
            assert actual == expected, (frame, expected, actual)
            stream.update(bytes.fromhex(expected[-1]))
    assert n == frames
    return {"frames": n, "predicted_buffers_sha256": stream.hexdigest()}


def check_handoff(cli, query, root, peer, halts, chain):
    """At the last common switch out of overscan, verify which rows crossed the seam."""
    from recording_archive import digest

    # The next frame, after this cut, must belong to both indexed campaigns.
    cuts = [f for f in halts[:-1] if f % len(STEPS) == 4]
    if not cuts:
        return None
    frame = cuts[-1] + 1
    late = ["--pixel", f"{frame},160,312", "--pixel", f"{frame},0,0"]
    early = ["--pixel", f"{frame},160,299"]
    peer_chain = json.loads((peer / "passed.json").read_bytes())["manifest_chain_sha256"]
    movie = digest(root / "input.movie")

    def lookup(folder, pin, points):
        report = query(
            [
                cli,
                "lookup-snes-ppu-lineage-campaign",
                folder / "campaign.jsonl",
                "--rom",
                root / "cycle.sfc",
                "--movie-sha256",
                movie,
                "--frame",
                str(frame),
                "--pixel-prg-offset",
                "0x2302",
                *points,
            ]
        )
        assert report["manifest_chain_sha256"] == pin
        return report["result"]["pixels"]

    explicit = lookup(root, chain, early + late)
    implicit = lookup(peer, peer_chain, late)
    previous, current, border = explicit.pop("examples")
    assert implicit.pop("examples") == [current, border] and implicit == explicit
    reverse = implicit["prg_lookup"]
    assert reverse["output_pixels"] == reverse["primary_pixels"] == 16
    assert reverse["selected_main_pairs"] == reverse["selected_sub_pairs"] == reverse["operand_pixels"] == 0
    assert reverse["first"] == dict(frame=frame, x=160, y=299) and reverse["last"] == dict(
        frame=frame, x=175, y=299
    )
    assert reverse["first_example"] == previous
    assert previous["field_source"]["kind"] == "previous_field"
    assert (
        previous["field_source"]["output_sha256"] == implicit["last_selected_frame"]["field"]["base_sha256"]
    )
    assert current["field_source"]["kind"] == "current"
    assert (
        border["field_source"]["kind"] == "border" and border["padding"] and "display_writers" not in border
    )
    for p, source, offset, level in ((previous, frame - 1, 0x2302, 7), (current, frame, 0x2300, 11)):
        assert p["frame"] == frame and p["field_source"]["frame"] == source
        word = p["main"]["chr"][0]
        assert word["first_use"]["frame"] == source and word["low"]["prg_offset"] == offset
        assert p["bgr555"] == brightness(31, level)
        register = p["display_writers"]["registers"]["2100"]
        assert register["value"] == level and register["writer"]["service"]["frame"] == source - 1
    assert previous["main"]["chr"][0]["low"]["matched_prg_input"]
    return dict(
        frame=frame,
        retained_source=previous["field_source"],
        hits=reverse["output_pixels"],
        first=reverse["first"],
        last=reverse["last"],
        output_sha256=current["output_sha256"],
    )
