#!/usr/bin/env python3
"""Verify the first Z80 M1 across independent cartridge launches from a declared save."""
import argparse
import copy
import hashlib
import json
import os
import subprocess
from contextlib import contextmanager
from pathlib import Path

from processor_clock import ROOT, Witness, free_port
from saved_coordinate import check_saved_coordinate
from z80_recording import CLASSES, LOOP, create_cartridge, inspect


@contextmanager
def launch(args, root, cart):
    root.mkdir()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(root / "home"), EMUCAP_REPO_ROOT=str(args.repo),
               EMUCAP_PORT=str(free_port()), EMUCAP_OPENMSX_BRIDGE_BIN=str(args.bin / "emucap-openmsx-bridge"))
    # Only the source writes the shared save. Replay sessions export into their own roots.
    shared = args.output / "save"
    if root == args.output / "source":
        shared.mkdir()
        env["EMUCAP_EXPORT_ROOT"] = str(shared)
    else:
        env["EMUCAP_MEMORY_IMPORT_ROOT"] = str(shared)
    if args.firmware:
        env["EMUCAP_OPENMSX_FIRMWARE"] = str(args.firmware)
    w = Witness(root, env, args.bin / "emucap-mcp")
    session = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        session = w.call("launch", dict(system=args.system, content_path=str(cart), display=False, sound=False))
        status = w.call("status")
        assert "external_save_alignment" in status["recording_capability"]["origins"]
        if status["state"] != "frozen":
            w.call("pause")
        yield w
    finally:
        try:
            if session:
                w.call("stop", dict(launch_id=session["launch_id"]))
        finally:
            w.process.close()


def acquire(args, cart):
    root = args.output / "source"
    with launch(args, root, cart) as w:
        target = args.pc if args.content else LOOP + 5  # Generated INC A follows LD R,A and LD A,12h.
        bp = w.call("set_breakpoint", dict(kind="exec", memory_type="memory", start=target,
                                          end=target, pause_on_hit=True))
        assert w.call("step", dict(unit="frames", count=500))["reason"] == "breakpoint"
        hit, = w.call("poll_events")["events"]
        assert hit["pc"] == target
        w.call("clear_breakpoint", dict(id=bp["id"]))
        state = args.output / "save" / "opening.state"
        observation = w.call("save_state", dict(path=str(state)))["serialization_observation"]
        regs = check_saved_coordinate(state, observation)
        before = observation["before"]
        peek = w.call("read_memory", dict(memory_type="memory", address=target, length=1))
        opcode = int(peek["hex"], 16)
        assert regs["PC"] == target
        if not args.content:
            assert opcode == cart.read_bytes()[target - 0x4000] == 0x3c
        align = {k.lower(): n for k, n in regs.items() if k != "IFF"}
        align.update(cpu="z80", system=args.system, content_sha256=hashlib.sha256(cart.read_bytes()).hexdigest(),
                     tick=before["processor_observation"]["clock"]["value"], vdp_frame=before["vdp_frame"],
                     opcode=opcode, iff1=bool(regs["IFF"] & 1), iff2=bool(regs["IFF"] & 2))
        mounted = Path(w.call("get_rom_info")["mounted_path"])
        return dict(path=str(state), bytes=observation["bytes"], sha256=observation["sha256"],
                    alignment_frames=0, alignment=align), mounted


def verify(args):
    args.output.mkdir(parents=True, exist_ok=False)
    cart = args.content.resolve() if args.content else args.output / "registers.rom"
    if not args.content:
        create_cartridge(cart)
    save, old_mount = acquire(args, cart)
    (args.output / "declaration.json").write_text(json.dumps(save, indent=2))
    # A retained old generation must not accidentally supply the cartridge to the new machine.
    assert old_mount.is_relative_to(args.output / "source")
    hidden = old_mount.with_suffix(".closed")
    if old_mount.exists():
        old_mount.rename(hidden)
    try:
        for name, partition in (("split", [1, 1]), ("whole", [2])):
            root = args.output / name
            with launch(args, root, cart) as w:
                def capture(params):
                    return w.call_result("debug", dict(operation="record_window",
                        known_capability_revision=w.call("status")["capability_revision"], arguments=params))

                refs = []
                for i, frames in enumerate(partition):
                    params = dict(origin="next_frame_boundary" if i else "external_save_alignment",
                                  frames=frames, event_classes=CLASSES, output_root=str(root))
                    if i == 0:
                        params["save_start"] = save
                        if name == "split":
                            for field in ("sha256", "pc", "af2", "tick", "vdp_frame", "opcode"):
                                wrong = copy.deepcopy(params)
                                start = wrong["save_start"]
                                if field == "sha256":
                                    start[field] = "0" * 64
                                else:
                                    start["alignment"][field] ^= 1
                                before = w.call("get_state")
                                response, failed = capture(wrong)
                                assert failed or response["integrity"] == "unverifiable", response
                                assert w.call("get_state") == before, field
                    ref, failed = capture(params)
                    assert not failed and ref["integrity"] == "complete", ref
                    rows, opening, _, _ = inspect(args.bin / "emucap", ref)
                    if i == 0:
                        tick, first = rows[0]
                        a = save["alignment"]
                        assert opening == (0, tick) and tick == a["tick"]
                        assert all(first[k] == v for k, v in a.items() if k in first)
                    refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
                f = save["alignment"]["vdp_frame"]
                index = root / "campaign.jsonl"
                scope = dict(origin="external_save_alignment", f_start=f, f_end=f + 2)
                index.write_text("".join(json.dumps(r) + "\n" for r in [scope, *refs]))
        compared = subprocess.check_output([args.bin / "emucap", "compare-instruction-campaigns",
                    args.output / "split/campaign.jsonl", args.output / "whole/campaign.jsonl"])
        (args.output / "comparison.json").write_bytes(compared)
    finally:
        if hidden.exists():
            hidden.rename(old_mount)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--firmware", type=Path)
    p.add_argument("--system", choices=("msx", "msx1", "msx2", "msx2p"), required=True)
    p.add_argument("--content", type=Path, help="record an operator-supplied raw cartridge")
    p.add_argument("--pc", type=lambda v: int(v, 0), help="executed Z80 address at which to save")
    a = p.parse_args()
    if bool(a.content) != (a.pc is not None) or (a.pc is not None and not 0 <= a.pc <= 0xffff):
        p.error("--content and a 16-bit --pc must be supplied together")
    a.output, a.repo, a.bin = a.output.resolve(), a.repo.resolve(), a.bin.resolve()
    verify(a)
