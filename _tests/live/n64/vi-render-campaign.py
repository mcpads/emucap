"""Match actual guest VI interrupt, field bit, acknowledgement and return to each graphics task."""

import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import struct
import subprocess

from compact_launch import ROOT, record
from compact_rows import decoded


def ins(op, s, t, imm):
    return op << 26 | s << 21 | t << 16 | (imm & 0xFFFF)


def early_rom():
    return runpy.run_path(
        str(ROOT / "_tests/live/n64/rendered-dispatch.py")
    )["early_task_rom"]()


def cartridge(path):
    rom = bytearray(early_rom())
    # The register bases address DMEM, RDRAM, MI, VI and SP respectively.
    code = [
        ins(15, 0, r, base)
        for r, base in (
            (8, 0xA400),
            (9, 0xA000),
            (10, 0xA430),
            (11, 0xA440),
            (12, 0xA404),
        )
    ]
    handler = [
        ins(35, 10, 13, 8),  # MI_INTR
        ins(43, 9, 13, 0x408),
        ins(35, 11, 13, 0x10),  # VI_CURRENT field bit
        ins(43, 9, 13, 0x40C),
        ins(43, 11, 0, 0x10),  # acknowledge VI
        ins(35, 10, 13, 8),
        ins(43, 9, 13, 0x410),
        ins(35, 9, 14, 0x400),
        ins(9, 14, 14, 1),
        ins(43, 9, 14, 0x400),
        ins(13, 0, 16, 1),
        0x42000018,  # release waiting branch and ERET
    ]
    for i in range(len(handler)):
        code += [ins(35, 8, 13, 0x300 + 4 * i), ins(43, 9, 13, 0x180 + 4 * i)]
    code += [
        ins(43, 9, 0, 0x400),
        ins(43, 9, 0, 0x404),
        ins(13, 0, 16, 0),
        ins(13, 0, 13, 1),
        ins(43, 8, 13, 0xFC0),
        ins(13, 0, 13, 0x80),
        ins(43, 10, 13, 0x0C),
        ins(13, 0, 13, 0x40),
        ins(43, 11, 13, 0),
        ins(13, 0, 13, 2),
        ins(43, 11, 13, 0x0C),
        ins(13, 0, 13, 524),
        ins(43, 11, 13, 0x18),
        ins(15, 0, 13, 0x3400),
        ins(13, 13, 13, 0x401),
        0x408D6000,
    ]
    wait = 0xA4000040 + 4 * len(code)
    code += [
        ins(4, 16, 0, -1),
        0,
        ins(13, 0, 16, 0),
        ins(35, 9, 14, 0x404),
        ins(9, 14, 14, 1),
        ins(43, 9, 14, 0x404),
        ins(13, 0, 13, 5),
        ins(43, 12, 13, 0x10),
        ins(4, 0, 0, -9),
        0,
    ]
    struct.pack_into(f">{len(code)}I", rom, 0x40, *code)
    struct.pack_into(f">{len(handler)}I", rom, 0x300, *handler)
    path.write_bytes(rom)
    return wait, len(handler)


def final_dispatch_by_frame(window):
    # Every physical segment remains bounded by the native recording limits.
    by_frame = {}
    for path in sorted((Path(window["bundle_path"]) / "events").glob("*.ndjson")):
        with path.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] == "n64_r4300_instruction_block":
                    payload = event["payload"]
                    by_frame[event["frame"]] = payload["ordinal"] + payload["rows"] - 1
    return {ordinal: frame for frame, ordinal in by_frame.items()}


def campaign(a, media, width, wait, handler_len):
    rendered = 0
    totals = dict(handler=0, eret=0, resume=0, render=0)
    prior_tick = None
    deltas = set()

    def observe(w, window, receipt):
        nonlocal rendered, prior_tick
        first = rendered
        endings = final_dispatch_by_frame(window)
        for ordinal, tick, state in decoded(dict(windows=[window])):
            pc, _, op, _ = struct.unpack_from("<4I", state)

            def reg(index):
                return struct.unpack_from("<Q", state, 16 + index * 8)[0]

            def cp0(index):
                return struct.unpack_from("<I", state, 16 + 34 * 8 + index * 4)[0]

            if pc == 0x80000180:
                assert cp0(12) & 2 and cp0(13) & 0x400 and cp0(14) == wait
                assert (
                    cp0(13) & 0x8000007C == 0
                )  # interrupt exception, outside a delay slot
                if prior_tick is not None:
                    deltas.add(tick - prior_tick)
                prior_tick = tick
                totals["handler"] += 1
            if pc == 0x80000184:
                assert reg(13) & 8
            if pc == 0x8000018C:
                assert (reg(13) & 1) == (totals["handler"] & 1)
            if pc == 0x80000198:
                assert not (reg(13) & 8)
            if pc == 0x80000180 + 4 * (handler_len - 1):
                assert op == 0x42000018 and reg(16) == 1 and cp0(14) == wait
                totals["eret"] += 1
            if pc == wait and reg(16) == 1:
                assert not (cp0(12) & 2)
                totals["resume"] += 1
            if pc == wait + 28:
                assert op == ins(43, 12, 13, 0x10) and reg(13) == 5
                assert endings.pop(ordinal) == rendered
                totals["render"] += 1
                rendered += 1
        assert not endings
        native = w.call("get_state")
        memory = w.call(
            "read_memory", dict(memory_type="rdram", address=0x400, length=20)
        )
        count, foreground, intr, current, acks = struct.unpack(
            ">5I", bytes.fromhex(memory["hex"])
        )
        assert native["vi_count"] == rendered == receipt["f_end"]
        assert count == foreground == rendered and intr & 8 and not (acks & 8), (
            count,
            foreground,
            rendered,
            intr,
            current,
            acks,
        )
        assert current & 1 == rendered % 2
        assert all(v == rendered for v in totals.values()), totals
        return dict(
            guest_vi=rendered, native_vi=native.get("vi_count"), fields=rendered - first
        )

    partition = [min(width, a.frames - i) for i in range(0, a.frames, width)]
    result = record(a, f"width-{width}", media, partition, None, observe=observe)
    return result, dict(
        counts=totals,
        irq_interval_ticks=sorted(deltas),
        native_vi=result["windows"][-1]["native_vi"],
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--window", type=int, default=8)
    a = p.parse_args()
    if a.window < 1 or a.frames < 4 * a.window:
        p.error("choose at least four windows for the seam control")
    a.native = None
    a.output.mkdir()
    media = a.output / "vi.z64"
    wait, n = cartridge(media)
    left, x = campaign(a, media, a.window, wait, n)
    right, y = campaign(a, media, 2 * a.window, wait, n)
    assert x == y and x["counts"]["handler"] == a.frames
    # The pre-existing immediate graphics-task cartridge completes two render stops before any VI.
    bare = a.output / "early-task.z64"
    bare.write_bytes(early_rom())

    def bare_vi(w, window, receipt):
        count = w.call("get_state")["vi_count"]
        assert count == 0 and receipt["f_end"] == 2
        return dict(native_vi=count)

    control = record(a, "render-only", bare, [2], 9, observe=bare_vi)
    control_count = control["windows"][0]["native_vi"]
    shutil.rmtree(Path(control["campaign"]).parent)
    bare.unlink()
    compare = json.loads(
        subprocess.check_output(
            [
                a.bin / "emucap",
                "compare-instruction-campaigns",
                left["campaign"],
                right["campaign"],
            ]
        )
    )
    assert (
        compare["first"]["runtime"]["server_build"]
        == compare["second"]["runtime"]["server_build"]
    )
    lines = Path(left["campaign"]).read_text().splitlines()
    bad = a.output / "omitted.jsonl"
    bad.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    fail = subprocess.run(
        [a.bin / "emucap", "verify-instruction-campaign", bad],
        text=True,
        capture_output=True,
    )
    assert fail.returncode and "seam" in fail.stderr
    (a.output / "proof.json").write_text(
        json.dumps(
            dict(
                guest=x,
                render_only=dict(vi=control_count, rendered=2),
                compare=compare,
                rejection=fail.stderr.strip(),
                rom=hashlib.sha256(media.read_bytes()).hexdigest(),
            ),
            indent=2,
        )
    )
    for c in (left, right):
        shutil.rmtree(Path(c["campaign"]).parent)
    bad.unlink()
    media.unlink()


if __name__ == "__main__":
    main()
