"""Check a SNES palette upload against independent DMA and renderer events.

With --alu, select a computed word by frame and CGRAM byte offset.
Add --pixel FRAME,X,Y for a pixel campaign to require that word at an
actual color input and compare the separate callback run's frozen PNG.
Use --pixels CAMPAIGN --pixel FRAME,X,Y --address OFFSET for a single
uploaded palette version regardless of whether the CPU computed it.
With --sram, select the first ROM through SRAM and WRAM palette example. Require a wide
CPU copy into a pair of WRAM slots, then adjacent manual DMA writes into
CGRAM. Follow every subsequent upload until a staging slot is overwritten.
Check the CPU copy and the first transfer and render in new launches.
"""

import argparse
import json
import runpy
from collections import defaultdict
from pathlib import Path

from recording_archive import digest
from support import ROOT

witness = runpy.run_path(str(Path(__file__).with_name("snes-ppu-sram-cpu.py")))
cpu, projection, ROW = witness["cpu"], witness["projection"], witness["ROW"]
capture = cpu["capture"]


def upload(word):
    """Identify a contiguous manual DMA upload from two physical WRAM slots."""
    left, right = word["low"]["steps"], word["high"]["steps"]
    assert left[-1] == right[-1] and left[-1]["offset"] == word["byte_offset"]
    store, first, latch, commit = left[-4:]
    store_hi, second, _ = right[-3:]
    steps = [first, latch, second, commit]
    assert [s["kind"] for s in steps] == ["wram", "cgram_latch", "wram", "cgram_write"]
    assert [s["ordinal"] for s in steps] == list(range(first["ordinal"], first["ordinal"] + 4))
    assert first["frame"] == commit["frame"]
    assert store["kind"] == store_hi["kind"] == "wram_write"
    assert first["offset"] == store["offset"] and second["offset"] == store_hi["offset"]
    assert first["offset"] + 1 == second["offset"] and commit["value"] == word["word_value"]
    assert len({s["channel"] for s in steps}) == 1 and not any(s["hdma"] for s in steps)
    return steps


def anchors(word):
    low, high = word["low"], word["high"]
    for lane in (low, high):
        assert lane["sram_writes"] and lane["wram_writes"] and lane["omitted_after_first_step"] == 0
    load, store = low["steps"][-5:-3]
    load_hi, store_hi = high["steps"][-4:-2]
    steps = [load, load_hi, store, store_hi]
    assert [s["kind"] for s in steps] == ["wram", "wram", "wram_write", "wram_write"]
    assert [s["ordinal"] for s in steps] == list(range(load["ordinal"], load["ordinal"] + 4))
    assert load["frame"] == store_hi["frame"]
    return steps + upload(word)


def check_cpu(steps, opened, rows, rom, instructions, events):
    fetches = defaultdict(list)
    for count, ev in events[steps[0]["frame"]]:
        fetches[count - 1].append(ev)
    leading = sum(e["payload"]["operation"] == 2 for e in fetches[-1])
    assert leading <= 1
    # The CLI emits zero-based dispatch ordinals. The native row stores
    # the number of fetches, including the instruction being serviced.
    start = steps[0]["dispatch_ordinal"] - opened - leading
    assert 0 <= start < len(instructions) - 2
    for pos in range(2):
        i = start + pos
        ins, nxt = instructions[i : i + 2]
        state = ins["payload"]
        end = nxt["clock"]["tick"]
        code, prior = witness["program_bytes"](rom, ins, fetches[i], end)
        assert code[0] in ((0xAD, 0xAF, 0xBF) if pos == 0 else (0x8D, 0x8F, 0x9F))
        pair = rows[2 * pos : 2 * pos + 2]
        for row in pair:
            assert row[1] == opened + i + leading + 1
            assert row[4] == state["pc"] and row[7] == state["opcode"]
            assert prior < row[0] <= end
            prior = row[0]
        witness["check_accumulator"](code, state, nxt["payload"], pair, load_kind=2, store_kind=4)
    return {"dispatches": 2, "accumulator": instructions[start + 1]["payload"]["a"]}


def uploads(root, word, steps):
    """Count only uploads from the same last writer of each physical staging byte."""
    load, _, store, high, first, _, _, commit = steps
    staging = (store["offset"], high["offset"])
    address = word["byte_offset"]
    source = color = False
    uses = commits = reads = 0
    begin = end = copy = None
    for bundle, scope, _ in projection["members"](root):
        if scope["f_end"] <= load["frame"]:
            continue
        for frame, opening, _, buf in projection["frames"](bundle, projection["SRAM"]):
            if frame < load["frame"]:
                continue
            for i, row in enumerate(ROW.iter_unpack(buf)):
                kind, offset = row[6], row[3]
                if kind not in (4, 7, 11):
                    continue
                ordinal = opening["ordinal"] + i + 1
                if kind == 4 and offset in staging:
                    source = ordinal == high["ordinal"]
                    if source:
                        assert frame == load["frame"] and i >= 3 and copy is None
                        pair = list(ROW.iter_unpack(buf[(i - 3) * ROW.size : (i + 1) * ROW.size]))
                        assert [r[0] for r in pair] == [s["master"] for s in steps[:4]]
                        copy = (opening["cpu"], pair)
                elif kind == 7 and offset == address:
                    color = False
                    if not source:
                        continue
                    assert i >= 3
                    lo, latch, hi, write = ROW.iter_unpack(buf[(i - 3) * ROW.size : (i + 1) * ROW.size])
                    assert (lo[6], latch[6], hi[6], write[6]) == (2, 6, 2, 7)
                    if (lo[3], hi[3]) != staging:
                        continue
                    assert all(r[2] >> 24 == 0x80 | first["channel"] for r in (lo, latch, hi, write))
                    assert (lo[4], hi[4]) == (0x2122, 0x2122)
                    assert (latch[4], write[4]) == (ordinal - 3, ordinal - 1)
                    assert (lo[5], hi[5]) == (store["value"], high["value"])
                    assert latch[5] == lo[5] and write[5] == word["word_value"]
                    if not commits:
                        assert ordinal == commit["ordinal"] and frame == commit["frame"]
                    color = True
                    commits += 1
                elif kind == 11 and offset == address and color:
                    assert row[5] == word["word_value"]
                    if not uses:
                        assert ordinal == word["first_use"]["ordinal"] and row[4] == word["reads"]
                        begin = frame
                    uses += 1
                    reads += row[4]
                    end = frame
    assert reads and copy
    return copy, {
        "commits": commits,
        "first_uses": uses,
        "reads": reads,
        "first_frame": begin,
        "last_frame": end,
    }


def color_inputs(point, word):
    """Match the physical version and both byte histories before starting a new launch."""
    matches = {}
    for side in point["composition"]["color_inputs"]:
        source = point.get(side, {})
        palette = source.get("palette")
        if not palette or palette["offset"] != word["byte_offset"]:
            continue
        assert palette["value"] == word["word_value"] and palette["reads"] == word["reads"]
        assert palette["first_use"] == word["first_use"]
        for lane in ("low", "high"):
            assert all(palette[lane][k] == v for k, v in word[lane].items())
        layer = ("bg1", "bg2", "bg3", "bg4", "obj", "backdrop").index(source["layer"])
        target = "shared" if layer < 4 else "sub" if side == "sub" else "main"
        matches[side] = (point["scanline"], point["pair_x"] - (side == "previous_main"), layer, target)
    assert matches, "selected output pixel does not use the chosen palette word"
    return matches


def bg_fetches(point, matches):
    """Check the first fetch for each retained tiled BG word at its native tick."""
    fetches = set()
    for side in matches:
        for word in point[side].get("chr", []):
            if word["reader"] == "bg_chr":
                use = word["first_use"]
                fetches.add((use["master"], use["scanline"], use["layer"], word["offset"], word["value"]))
    return fetches


def check_callbacks(bundle, word, steps, matches=None, fetches=()):
    """Compare both DMA bus services per byte, then count the word's individual uses."""
    use = word["first_use"]
    expected = []
    for i, step in enumerate(steps):
        # The final bus write is the unmasked high byte, unlike the committed CGRAM word.
        value = steps[i & ~1]["value"]
        expected.append(
            (step["frame"], step["master"], step["bus_address"], 4 + (i & 1), step["channel"], False, value)
        )
    actual, pixel, count = [], None, 0
    pending = set((matches or {}).values())
    missing_bg = set(fetches)
    with (bundle / "events/segment-000.ndjson").open("rb") as stream:
        for line in stream:
            event = json.loads(line)
            kind = event["class"]
            if kind not in ("snes_transfer_access", capture["CG"], capture["BG"]):
                continue
            tick, frame, p = event["clock"]["tick"], event["frame"], event["payload"]
            if kind == capture["BG"]:
                if frame == use["frame"]:
                    missing_bg.discard((tick, p["scanline"], p["layer"], p["address"] * 2, p["value"]))
            elif kind == "snes_transfer_access":
                if expected[0][1] <= tick <= expected[-1][1]:
                    actual.append(
                        (frame, tick, p["bus_address"], p["operation"], p["channel"], p["hdma"], p["value"])
                    )
            elif frame == use["frame"] and p["address"] * 2 == word["byte_offset"]:
                assert p["value"] == word["word_value"]
                location = (p["scanline"], p["pixel_x"], p["layer"], ["shared", "main", "sub"][p["target"]])
                pending.discard(location)
                if count == 0:
                    pixel = (tick, *location)
                count += 1
    assert actual == expected
    assert not pending, ("missing color input callbacks", pending)
    assert not missing_bg, ("missing BG fetch callbacks", missing_bg)
    assert pixel == tuple(use[k] for k in ("master", "scanline", "pixel_x", "layer", "target"))
    assert count == word["reads"], "select a word with only one consumed version in the first frame"
    return {"dma_events": len(actual), "renderer_callbacks": count}


def observe(args, movie, report, word, steps):
    root = args.output / "dma"
    first, last = steps[0]["frame"], word["first_use"]["frame"]
    matches = None
    if args.pixel:
        from snes_ppu_pixels import frozen_png, verify_screenshot

        pixels = report["result"]["pixels"]
        (point,) = pixels["examples"]
        verified = pixels["last_selected_frame"]
        assert point["frame"] == last == verified["frame"] and not point["padding"]
        matches = color_inputs(point, word)
    with capture["session"](args, root, args.rom) as (control, status):
        prefix = root / "witness.movie"
        prefix.write_bytes(b"".join(movie[:last]))
        bundle, manifest, rec = capture["record_window"](
            control,
            status,
            root,
            args.rom,
            last,
            prefix,
            block=projection["SRAM"],
            semantic=True,
            transfer_start=first,
        )
        assert manifest["runtime"]["launch_id"] == status["runtime_instance"]["launch_id"]
        if matches:
            png = frozen_png(control, root, last + 1)
    scope = manifest["scope"]
    assert scope["origin"] == "reset_release" and (scope["f_start"], scope["f_end"]) == (first, last + 1)
    assert manifest["runtime"]["runtime_components_sha256"] == report["runtime_components_sha256"]
    assert digest(bundle / "input.movie") == digest(prefix)
    assert all(digest(bundle / m["path"]) == m["sha256"] for m in manifest["members"])
    assert all(c["armed"] and not c["dropped"] for c in manifest["terminal"]["event_classes"])
    fetches = bg_fetches(point, matches) if matches else set()
    checked = check_callbacks(bundle, word, steps, matches, fetches)
    if matches:
        endpoint = dict(
            output_width=verified["width"],
            output_overscan=verified["overscan"],
            output_frame=last + 1,
            output_sha256=verified["output_sha256"],
            pixels_sha256=verified["pixels_sha256"],
        )
        verify_screenshot(png, endpoint, verified)
        checked["pixel"] = dict(
            x=point["x"],
            y=point["y"],
            bgr555=point["bgr555"],
            brightness=point["registers"]["brightness"],
            color_callbacks=matches,
            bg_first_fetches=sorted(fetches),
            screenshot_sha256=digest(png),
            output_sha256=verified["output_sha256"],
        )
    checked["manifest_sha256"] = rec["manifest_sha256"]
    return manifest["runtime"]["launch_id"], checked


def main():
    if not __debug__:
        raise SystemExit("This test requires enabled assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--expected-build", required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--sram", type=Path)
    source.add_argument("--alu", type=Path)
    source.add_argument("--pixels", type=Path)
    parser.add_argument("--frame", type=int)
    parser.add_argument("--pixel", metavar="FRAME,X,Y", help="require a matching color input")
    parser.add_argument("--address", type=lambda v: int(v, 0), help="even CGRAM byte offset")
    for key in ("rom", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument(
        "--require-all", action="store_true", help="require this one word to cover every SRAM use"
    )
    args = parser.parse_args()
    if args.pixels:
        if not args.pixel or args.address is None or args.frame is not None or args.require_all:
            parser.error("use --pixels with --pixel FRAME,X,Y and --address only")
        try:
            args.frame = int(args.pixel.split(",", 1)[0])
        except ValueError:
            parser.error("expected --pixel FRAME,X,Y")
    elif args.alu:
        if args.frame is None or args.address is None or args.require_all:
            parser.error("--alu requires --frame and --address and cannot use --require-all")
    elif args.frame is not None or args.address is not None or args.pixel is not None:
        parser.error("--frame, --address and --pixel cannot be used with --sram")
    root, args.bin, args.rom, args.output = [
        p.resolve() for p in (args.sram or args.alu or args.pixels, args.bin, args.rom, args.output)
    ]
    cli = args.bin / "emucap"
    inputs = {
        p: digest(p)
        for p in (args.rom, cli, args.bin / "emucap-mcp", root / "input.movie", root / "campaign.jsonl")
    }
    movie = (root / "input.movie").read_bytes().splitlines(True)
    if args.alu or args.pixels:
        block = projection["read"](root / "full.json")["event_block"]
        assert block in (
            projection["ALU"],
            projection["INDEXED_ALU"],
            projection["POWER"],
            *projection["OUTPUTS"],
        )
        query = ("--reader", "palette", "--frame", str(args.frame), "--address", str(args.address))
        if args.alu:
            query += ("--require-computed",)
        if args.pixel is not None:
            if block not in projection["OUTPUTS"]:
                parser.error("--pixel requires a pixel campaign")
            query += ("--pixel", args.pixel)
    else:
        block = projection["SRAM"]
        query = ("--require-sram", "--require-wram")
    report = projection["replay"](cli, root, args.rom, block, *query, "--examples", "1")
    assert report["media_sha256"] == inputs[args.rom] and report["f_end"] == len(movie) + 1
    assert report["input_movie_sha256"] == inputs[root / "input.movie"]
    result = report["result"]
    palette = result["readers"]["palette"]
    (word,) = palette["examples"]
    if args.alu or args.pixels:
        assert palette["reads"] == word["reads"] > 0
        if args.alu:
            assert palette["reads"] == palette["computed"]
        assert word["first_use"]["frame"] == args.frame and word["byte_offset"] == args.address
        transfers = upload(word)
        args.output.mkdir(mode=0o700)
        launch, checked = observe(args, movie, report, word, transfers)
        assert launch != report["launch_id"]
        assert all(digest(p) == sha for p, sha in inputs.items())
        out = dict(
            manifest_chain_sha256=report["manifest_chain_sha256"],
            native_rows_sha256=report["native_rows_sha256"],
            cli_sha256=inputs[cli],
            control_sha256=inputs[args.bin / "emucap-mcp"],
            frame=args.frame,
            byte_offset=args.address,
            word_value=word["word_value"],
            upload_frame=transfers[0]["frame"],
            launch_id=launch,
            **checked,
        )
        capture["write_json"](args.output / "passed.json", out)
        print(json.dumps(out))
        return
    steps = anchors(word)
    copy, counted = uploads(root, word, steps)
    assert counted["reads"] <= palette["rom_reads_via_sram_and_wram"]
    total = sum(r["reads_with_sram"] for r in result["readers"].values())
    complete = counted["reads"] == total
    assert not args.require_all or complete, "other reads used SRAM"
    args.output.mkdir(mode=0o700)
    start = steps[0]["frame"]
    launch, pin, ins, events = cpu["collect"](
        args, args.output / "cpu", report, movie, start, start + 1, extra="snes_content_read"
    )
    origin = check_cpu(steps, *copy, args.rom.read_bytes(), ins, events)
    origin["manifest_sha256"] = pin
    other, observed = observe(args, movie, report, word, steps[4:])
    assert len({launch, report["launch_id"], other}) == 3
    assert all(digest(p) == sha for p, sha in inputs.items())
    out = {
        "manifest_chain_sha256": report["manifest_chain_sha256"],
        "native_rows_sha256": report["native_rows_sha256"],
        "cli_sha256": inputs[cli],
        "control_sha256": inputs[args.bin / "emucap-mcp"],
        "byte_offset": word["byte_offset"],
        "prg_offsets": [word[k]["prg_offset"] for k in ("low", "high")],
        "all_sram_uses": complete,
        "cpu": origin,
        "first_upload": observed,
        "lifetime": counted,
    }
    capture["write_json"](args.output / "passed.json", out)
    print(json.dumps(out))


if __name__ == "__main__":
    main()
