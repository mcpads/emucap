#!/usr/bin/env python3
"""Compare the next native dispatch at a saved Xbox VBlank, including a new VM on a disk copy."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
from unittest.mock import patch

from fifo_saved_state import sha256
from gpio_restore import Machine
from instruction_count import ROOT, Witness, fixture, free_port


def step(w, unit, count=1):
    r = w.call("step", {"unit": unit, "count": count})
    assert r["status"] == "completed", r


def first_instruction(w, fence):
    step(w, "instructions")
    trace = w.call("debug", {
        "known_capability_revision": w.call("status")["capability_revision"],
        "operation": "get_trace", "arguments": {"count": 1},
    })
    row, = trace["trace"]
    assert row["ordinal"] == fence["next_ordinal"] and row["epoch"] == fence["epoch"]
    return struct.pack("<QQ", row["ordinal"], row["clock"]["tick"]) + bytes.fromhex(row["cells_le"])


def managed_window(w, work, cli, references=None, decl=None, frames=1):
    ref = w.call("debug", {
        "known_capability_revision": w.call("status")["capability_revision"],
        "operation": "record_window", "arguments": {
            "origin": "external_save_alignment" if decl else "next_frame_boundary", "frames": frames,
            "output_root": str(work), **({"save_start": decl} if decl else {}),
            "event_classes": ["frame_boundary", "xbox_x86_save_fence" if decl else "xbox_x86_instruction_fence",
                              "xbox_x86_instruction_block", "frame_completed"],
            "limits": {"max_bytes": 64 * 1024**2, "max_host_ms": 120000, "max_events": 4096},
        },
    })
    assert ref["integrity"] == "complete", ref
    if references is not None:
        references.append((ref["bundle_path"], ref["manifest_sha256"]))
    path = Path(ref["bundle_path"])
    receipt = json.loads(subprocess.check_output([cli, "verify-instruction-trace", path,
                                                  "--manifest-sha256", ref["manifest_sha256"]]))
    blocks = []
    for part in sorted((path / "events").glob("*.ndjson")):
        with part.open() as stream:
            for line in stream:
                event = json.loads(line)
                if event["class"] == "xbox_x86_instruction_block":
                    blocks.append(hashlib.sha256(bytes.fromhex(event["payload"]["block_hex"])).hexdigest())
    coverage = receipt["producer_coverage"]
    assert coverage["status"] == "native_ordinals"
    assert receipt["instruction_records"] == coverage["end_ordinal_exclusive"] - coverage["first_ordinal"]
    return coverage["first_ordinal"], coverage["end_ordinal_exclusive"], blocks


def independent_dispatch(native, state, disc, work):
    storage = state["storage"]
    source = Path(storage["hdd_path"]).parent
    machine = work / "independent-machine"
    shutil.copytree(source, machine)
    eeprom = bytes.fromhex(storage["eeprom_hex"])
    assert hashlib.sha256(eeprom).hexdigest() == storage["eeprom_sha256"]
    (machine / Path(storage["eeprom_path"]).name).write_bytes(eeprom)
    for name, key in [("mcpx.bin", "mcpx_sha256"), ("flash.bin", "flash_sha256")]:
        assert sha256(machine / name) == state["machine_inputs"][key]
    assert sha256(native) == state["host_build"]["binary_sha256"]
    assert sha256(disc) == state["media"]["sha256"]
    config = work / "fresh.toml"
    config.write_text((source.parent / "xemu.toml").read_text().replace(str(source), str(machine)))
    with patch.dict(os.environ, EMUCAP_XEMU_GUEST_DISPATCH="1"):
        with Machine(native, config, disc, work / "fresh.log") as vm:
            vm.snapshot("loadvm", storage["snapshot_tag"])
            def dispatch(op, argument=0, limit=0):
                return vm.cmd("xemu-emucap-dispatch", operation=op, argument=argument, limit=limit)["text"]
            frame, epoch, ordinal, tick = map(int, dispatch("position").split())
            assert [frame, ordinal, tick] == [state["vblank"][k] for k in ("frame", "next_ordinal", "tcg_icount")]
            vm.step()
            assert list(map(int, dispatch("status").split()))[1:4] == [epoch, ordinal+1, 1]
            first = bytes.fromhex(dispatch("ring"))
            vm.snapshot("loadvm", storage["snapshot_tag"])
            assert int(dispatch("start", frame, 8000000).split()[2]) == ordinal
            vm.cmd("xemu-emucap-arm-frame-step", count=1)
            assert vm.rsp("c").startswith(("T", "S"))
            end_frame, _, end, _, count, _ = map(int, dispatch("finish", frame+1).split())
            assert end_frame == frame+1
            blocks = [hashlib.sha256(bytes.fromhex(dispatch("part", i))).hexdigest() for i in range(count)]
            assert dispatch("clear") == "ok"
            return first, (ordinal, end, blocks)


def verify(a, work):
    fw, disc = fixture(work, a.hdd_template)
    (fw / "xemu_eeprom.bin").write_bytes(bytes(256))
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(work / "home"), EMUCAP_XEMU_FIRMWARE=str(fw),
               EMUCAP_XEMU_BRIDGE_BIN=str(a.bin / "emucap-xemu-bridge"),
               EMUCAP_XEMU_QUALIFICATION_SHIFT="3")
    w = Witness(work, env, a.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("xbox", disc, execution_profile="instruction_recording")
        assert launch["launched"], launch
        step(w, "instructions", 7)
        off = w.call("save_state", {"path": str(work / "decode.json")})
        assert off["boundary"] == "frozen" and off["vblank"] is None
        step(w, "frames")
        # Execute a 512-iteration loop followed by CLI and HLT. The next
        # frame includes all loop iterations and an idle suffix.
        pc = w.call("get_state")["state"]["cpu.eip"]
        assert 0x700 <= pc <= 0x702
        w.call("write_memory", {"memory_type": "main", "address": pc, "hex": "b9000240e2fdfaf4"})
        path = work / "vblank.json"
        marked = w.call("save_state", {"path": str(path)})
        state = json.loads(path.read_bytes())
        fence = state["vblank"]
        assert marked["boundary"] == "frame_boundary" and marked["vblank"] == fence
        references = []
        original_window = managed_window(w, work, a.bin / "emucap", references)
        assert original_window[0] == fence["next_ordinal"]
        assert original_window[1] - original_window[0] == 1027
        assert original_window[2]
        w.call("load_state", {"path": str(path)})
        repeated_window = managed_window(w, work, a.bin / "emucap", references)
        assert original_window == repeated_window
        restored = w.call("load_state", {"path": str(path)})
        assert restored["vblank"]["epoch"] != fence["epoch"]
        first = first_instruction(w, restored["vblank"])
        forged = work / "forged.json"
        altered = json.loads(path.read_bytes())
        altered["vblank"]["next_ordinal"] += 1
        forged.write_text(json.dumps(altered))
        before = w.call("get_state")
        error, failed = w.call_result("load_state", {"path": str(forged)})
        assert failed and "prior frozen state was restored" in str(error), error
        after = w.call("get_state")
        assert before["state"]["cpu.eip"] == after["state"]["cpu.eip"]
        assert before["state"]["cpu.cs"] == after["state"]["cpu.cs"]
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()

    fresh, fresh_window = independent_dispatch(a.native, state, disc, work)
    assert fresh == first and len(fresh) == 596
    assert fresh_window == original_window
    from image_state import verify_restore
    image_result = verify_restore(a, work, state, path, disc, fw, original_window, managed_window, references, first)
    return dict(image_restore=image_result, fence=fence, restored=restored["vblank"], off_boundary=off["boundary"],
                native_sha256=sha256(a.native), first_row_sha256=hashlib.sha256(first).hexdigest(),
                first_pc=struct.unpack_from("<I", first, 16)[0], cells=145,
                start_ordinal=original_window[0], end_ordinal=original_window[1],
                block_sha256=original_window[2],
                rejected_changed_ordinal=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--hdd-template", type=Path, required=True)
    p.add_argument("--native", type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-vblank-") as tmp:
        result = verify(a, Path(tmp).resolve())
    a.output.write_text(json.dumps(result, indent=2) + "\n")
