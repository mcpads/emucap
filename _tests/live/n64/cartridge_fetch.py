#!/usr/bin/env python3
"""Resolve actual direct and TLB-mapped cartridge execution in all three N64 dump formats."""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess

from joybus_recording import CLASSES, ROOT, Witness, address, bytes_for, crc, free_port, rom

DIRECT = 0xB0092000
VIRTUAL = 0xC1240000
ROUTINE_OFFSET = 0x91000
RAM_CALLER = 0x800FB45C
LANES = {"z64": [0, 1, 2, 3], "v64": [1, 0, 3, 2], "n64": [3, 2, 1, 0]}


def image(template, path, fmt):
    rom(template, path)
    data = bytearray(path.read_bytes())
    caller = 0x1000 + RAM_CALLER - int.from_bytes(data[8:12], "big")
    data[caller:caller + 8] = bytes_for(address(31, DIRECT))
    # Reserve one global TLB page for the generated ROM routine. The original
    # caller still returns through the saved RA on its guest stack.
    def mtc0(reg, cp0):
        return 0x40800000 | (reg << 16) | (cp0 << 11)
    pfn = (0x10000000 + ROUTINE_OFFSET) >> 12
    code = [mtc0(0, 0), mtc0(0, 5)] + address(26, VIRTUAL) + [mtc0(26, 10)]
    code += address(27, (pfn << 6) | 7) + [mtc0(27, 2)]
    code += address(27, 1) + [mtc0(27, 3), 0x42000002, (26 << 21) | 8, 0]
    stub = bytes_for(code)
    pos = DIRECT & 0xFFFFFF
    assert not any(data[pos:pos + len(stub)])
    data[pos:pos + len(stub)] = stub
    data[16:24] = crc(data)
    raw = bytearray(len(data))
    for i, lane in enumerate(LANES[fmt]):
        raw[lane::4] = data[i::4]
    path.write_bytes(raw)
    return data


def verify(out, fmt, cli):
    out.mkdir(parents=True, exist_ok=False)
    adapter = ROOT / "adapters/mupen64plus"
    version = next(line.split("=", 1)[1] for line in (adapter / "upstream.lock").read_text().splitlines()
                   if line.startswith("M64P_VERSION="))
    template = adapter / "work" / f"mupen64plus-bundle-src-{version}/test/m64p_test_rom.v64"
    media = out / ("diagnostic." + fmt)
    canonical = image(template, media, fmt)
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / "home"), EMUCAP_PORT=str(free_port()),
               EMUCAP_REPO_ROOT=str(ROOT))
    env.pop("EMUCAP_M64P_BIN", None)
    env.pop("EMUCAP_M64P_ROOT", None)
    w = Witness(out, env)
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch", dict(system="n64", content_path=str(media), display=False, sound=False))
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
        at = w.call("step", dict(unit="frames", count=1))["frame"]
        while at < 90:
            at = w.call("step", dict(unit="frames", count=min(30, 90-at)))["frame"]
        ref = w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
            arguments=dict(event_classes=CLASSES, frames=1, origin="next_frame_boundary", output_root=str(out))))
        assert ref["integrity"] == "complete", ref
        assert status["processor_clock_capability"]["cartridge_fetch"]["source"] == "rom_open_bytes"
        media_hash = hashlib.sha256(media.read_bytes()).hexdigest()
        # Move only this generated input after recording. A stopped debugger must still
        # resolve its launch bytes, even if the original pathname no longer exists.
        opened_media = media.with_suffix(".opened")
        media.rename(opened_media)
        samples = []
        for pc, offset in [(DIRECT, DIRECT & 0xFFFFFF), (VIRTUAL, ROUTINE_OFFSET), (RAM_CALLER, None)]:
            w.call("set_breakpoint", dict(kind="exec", memory_type="cpu", start=pc, end=pc, pause_on_hit=True))
            w.call("step", dict(unit="frames", count=3))
            stopped = w.call("get_state")
            assert stopped["state"]["pc"] == pc, stopped
            w.call("clear_all_breakpoints")
            w.call("step", dict(unit="instructions", count=1))
            sample = w.call("get_state")["last_dispatch"]
            assert sample["pc"] == pc and sample["runtime_generation"] == launch["launch_id"]
            source = sample["cartridge_fetch"]
            if offset is None:
                assert source is None
            else:
                assert source == dict(media_sha256=media_hash, byte_order=fmt,
                    file_byte_offsets=[offset+i for i in LANES[fmt]], matches_image=True,
                    image_word=int.from_bytes(canonical[offset:offset+4], "big"))
            samples.append(sample)
    finally:
        if media.with_suffix(".opened").exists():
            media.with_suffix(".opened").rename(media)
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()

    def lookup(pc, raw=media, capture=ref, ordinal=None):
        selection = [] if ordinal is None else ["--typed-ordinal", str(ordinal)]
        return subprocess.run([cli, "lookup-n64-cart-fetch", capture["bundle_path"],
            "--manifest-sha256", capture["manifest_sha256"], "--rom", raw, "--address", hex(pc), *selection],
            capture_output=True, text=True)

    receipts = []
    for pc, offset in [(DIRECT, DIRECT & 0xFFFFFF), (VIRTUAL, ROUTINE_OFFSET), (RAM_CALLER, None)]:
        result = lookup(pc)
        assert result.returncode == 0, result.stderr
        r = json.loads(result.stdout)
        assert r["byte_order"] == fmt and 0 < r["verified_cartridge_fetches"] < r["instruction_records"]
        if offset is None:
            assert not r["locations"] and r["pc_fetches_outside_image"] > 0
        else:
            loc, = r["locations"]
            assert loc["physical_address"] == 0x10000000 + offset and loc["occurrences"] >= 1
            assert loc["file_byte_offsets"] == [offset + i for i in LANES[fmt]]
            assert loc["opcode"] == int.from_bytes(canonical[offset:offset+4], "big")
            result = lookup(pc, ordinal=loc["first_ordinal"])
            assert result.returncode == 0, result.stderr
            typed = json.loads(result.stdout)["typed_dispatch"]
            assert typed["placed_pc"] == pc | 0xffffffff00000000
            assert typed["media_relation"] == "matches_cartridge"
            assert typed["instruction_bytes"] == list(canonical[offset:offset+4])
            assert typed["following_dispatches"][0]["pc"] == pc + 4
            assert typed["static_control"]["fallthrough_pc"] == typed["placed_pc"] + 4
            assert typed["at"]["delay_slot"] is False
            assert typed["at"]["physical_address"] == loc["physical_address"]
            if pc == VIRTUAL:
                sp, = typed["gpr_changes_to_next_dispatch"]
                assert sp["index"] == 29
                assert int(sp["after"], 16) == (int(sp["before"], 16) - 64) & 0xffffffffffffffff
            r["typed_dispatch"] = typed
        receipts.append(r)

    # JR k0 is the last transfer in the direct-mapped stub. The next guest
    # dispatch is its delay slot, then execution continues on the TLB page.
    stub = DIRECT & 0xffffff
    jump_offset = canonical.index(bytes_for([(26 << 21) | 8]), stub, stub + 0x80)
    jump_pc = DIRECT + jump_offset - stub
    located = lookup(jump_pc)
    assert located.returncode == 0, located.stderr
    jump_location, = json.loads(located.stdout)["locations"]
    chosen = lookup(jump_pc, ordinal=jump_location["first_ordinal"])
    assert chosen.returncode == 0, chosen.stderr
    jump = json.loads(chosen.stdout)["typed_dispatch"]
    slot, destination = jump["following_dispatches"]
    assert jump["static_control"]["action"] == "transfer"
    assert jump["static_control"]["direct_target_pc"] is None
    assert jump["static_control"]["delay_slot_execution"] == "always"
    assert jump["static_control"]["delay_slot_pc"] == slot["pc"] | 0xffffffff00000000
    assert slot["delay_slot"] and not destination["delay_slot"] and destination["pc"] == VIRTUAL

    wrong = bytearray(media.read_bytes())
    wrong[-1] ^= 1
    other = out / "modified.rom"
    other.write_bytes(wrong)
    assert "differs from ROM_OPEN" in lookup(DIRECT, other).stderr
    # A changed served opcode must fail even when looking up a different PC
    # and when the event stream and manifest have valid replacement hashes.
    member = next((Path(ref["bundle_path"]) / "events").glob("*.ndjson"))
    idx = 0
    for line in member.open():
        e = json.loads(line)
        if e["class"] == "n64_r4300_instruction":
            if e["payload"]["pc"] == VIRTUAL:
                break
            idx += 1
    else:
        raise AssertionError("missing mapped dispatch")
    forge = importlib.import_module("snes-poll-recording").change_poll_counter
    changed = forge(out, ref, "opcode", ("n64_r4300_instruction",), occurrence=idx, xor_mask=1)
    assert "fetch differs from cartridge" in lookup(RAM_CALLER, capture=changed).stderr
    (out / "result.json").write_text(json.dumps(dict(ref=ref, receipts=receipts, tlb_jump=jump, live_dispatches=samples), indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--format", choices=LANES, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = parser.parse_args()
    verify(args.output.resolve(), args.format, args.cli)
