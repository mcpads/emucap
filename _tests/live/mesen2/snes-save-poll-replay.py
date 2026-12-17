#!/usr/bin/env python3
"""Verify joint SNES CPU/latch dispatch from an independently aligned external save."""

import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

common = importlib.import_module("snes-reset-poll-replay")
fixture = importlib.import_module("snes-poll-recording").fixture


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native-context", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    a = parser.parse_args()
    classes = common.CLASSES + (["mesen_controller_poll_context"] if a.native_context else [])
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom, state = out / "poll.sfc", out / "entry.mss"
    fixture(rom)
    image = bytearray(rom.read_bytes())
    # Keep the CPU dispatching between NMIs to sample the first post-step instruction independently.
    assert image[7] == 0xCB
    image[7] = 0xEA
    image[0x7FDC:0x7FE0] = bytes.fromhex("ffff0000")
    checksum = sum(image) & 0xFFFF
    image[0x7FDC:0x7FE0] = (checksum ^ 65535).to_bytes(2, "little") + checksum.to_bytes(
        2, "little"
    )
    rom.write_bytes(image)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=os.getenv("EMUCAP_REPO_ROOT", str(ROOT)),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if a.binary:
        env["MESEN_BIN"] = str(a.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(out, env)
    launch = None

    def debug(op, args, error=False):
        return w.call(
            "debug",
            dict(
                operation=op,
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=args,
            ),
            error=error,
        )

    def record(origin, **opts):
        error = opts.pop("error", False)
        return debug(
            "record_window",
            dict(
                origin=origin,
                frames=opts.pop("frames", 1),
                output_root=str(out),
                event_classes=classes,
                **opts,
            ),
            error,
        )

    def verify(ref):
        return json.loads(
            subprocess.check_output(
                [
                    ROOT / "target/release/emucap",
                    "verify-snes-controller-polls",
                    ref["bundle_path"],
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                ]
            )
        )

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen("snes", rom, execution_profile="repeatable")
        w.call("step", dict(unit="instructions", count=2))
        saved = w.call("save_state", dict(path=str(state), snapshot_key="before-input"))
        assert saved["receipt_issued"]
        w.call("load_state", dict(path=str(state)))
        w.call("step", dict(unit="frames", count=1))
        w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="snesMemory",
                start=0,
                end=0xFFFFFF,
                pause_on_hit=False,
            ),
        )
        w.call("step", dict(unit="instructions", count=3))
        hit = next(
            e for e in w.call("poll_events", {})["events"] if e.get("kind") == "exec"
        )
        regs, clock = hit["regs"], hit["processor_observation"]
        anchor = {k: regs[k] for k in ("pc", "a", "x", "y", "d", "sp")}
        anchor.update(
            master_clock=clock["master_clock"],
            cpu_cycle=clock["clock"]["value"],
            db=regs["dbr"],
            p=regs["ps"],
            emulation=True,
        )
        save = dict(
            path=str(state),
            bytes=state.stat().st_size,
            sha256=hashlib.sha256(state.read_bytes()).hexdigest(),
            alignment_frames=1,
            alignment=anchor,
        )
        (out / "declared.json").write_text(json.dumps(save, indent=2))
        w.call("stop", dict(launch_id=launch["launch_id"]))
        launch = None
        for trial in ("wrong-hash", "wrong-reg", "match"):
            launch = w.launch_frozen("snes", rom, execution_profile="repeatable")
            kwargs = dict(save_start=save, poll_replay=common.plan([1, 0]))
            if trial != "match":
                if trial == "wrong-hash":
                    kwargs["save_start"] = dict(save, sha256="0" * 64)
                else:
                    kwargs["save_start"] = dict(
                        save, alignment=dict(anchor, x=anchor["x"] ^ 1)
                    )
                before = set(out.glob("capture-*"))
                bad = record("external_save_alignment", **kwargs, error=True)
                assert set(out.glob("capture-*")) == before and (
                    "digest" in str(bad)
                    or "identity" in str(bad)
                    or "alignment_failed" in str(bad)
                ), bad
                assert debug("read_input_polls", {})["replay_remaining"] == 0
            else:
                ref = record("external_save_alignment", **kwargs)
                receipt = verify(ref)
                assert receipt["polls"] == receipt["replayed"] == 2, receipt
                assert receipt["instruction_trace"]["save_start"] == {
                    k: v for k, v in save.items() if k != "path"
                }
                root = Path(ref["bundle_path"])
                assert (root / "initial.state").read_bytes() == state.read_bytes()
                first = importlib.import_module(
                    "snes-save-alignment"
                ).first_instruction(root, "snes_cpu_dispatch")
                assert (
                    first == anchor and first["master_clock"] == receipt["opening_tick"]
                )
                assert (
                    w.call(
                        "read_memory",
                        dict(memory_type="snesMemory", address=0x10, length=2),
                    )["hex"]
                    == "0100"
                )
                cur = debug("read_input_polls", {})
                debug(
                    "queue_input_poll_replay",
                    dict(
                        generation=cur["generation"],
                        clock_epoch=cur["clock_epoch"],
                        after_sequence=cur["last_sequence"],
                        entries=common.plan([0, 1])["entries"],
                    ),
                )
                cont = record("next_frame_boundary")
                next_receipt = verify(cont)
                for left, right in [
                    ("closing_tick", "opening_tick"),
                    ("closing_native_count", "opening_native_count"),
                    ("end_cpu_ordinal_exclusive", "first_cpu_ordinal"),
                    ("clock_epoch", "clock_epoch"),
                ]:
                    assert receipt[left] == next_receipt[right]
                assert (
                    w.call(
                        "read_memory",
                        dict(memory_type="snesMemory", address=0x10, length=2),
                    )["hex"]
                    == "0001"
                )
                index = out / "index.jsonl"
                index.write_text(
                    "\n".join(
                        json.dumps(row)
                        for row in [
                            dict(
                                origin="external_save_alignment",
                                f_start=receipt["f_start"],
                                f_end=next_receipt["f_end"],
                            ),
                            *[
                                {k: r[k] for k in ("bundle_path", "manifest_sha256")}
                                for r in (ref, cont)
                            ],
                        ]
                    )
                    + "\n"
                )
                campaign = json.loads(
                    subprocess.check_output(
                        [
                            ROOT / "target/release/emucap",
                            "verify-instruction-campaign",
                            index,
                        ]
                    )
                )
                (out / "receipt.json").write_text(
                    json.dumps(
                        dict(
                            start=receipt, continuation=next_receipt, campaign=campaign
                        ),
                        indent=2,
                    )
                )
            w.call("stop", dict(launch_id=launch["launch_id"]))
            launch = None
        launch = w.launch_frozen("snes", rom, execution_profile="repeatable")
        whole = record(
            "external_save_alignment",
            frames=2,
            save_start=save,
            poll_replay=common.plan([1, 0, 0, 1]),
        )
        whole_receipt = verify(whole)
        assert whole_receipt["polls"] == whole_receipt["replayed"] == 4
        whole_index = out / "continuous.jsonl"
        scope = dict(
            origin="external_save_alignment",
            f_start=whole_receipt["f_start"],
            f_end=whole_receipt["f_end"],
        )
        whole_index.write_text(
            json.dumps(scope)
            + "\n"
            + json.dumps({k: whole[k] for k in ("bundle_path", "manifest_sha256")})
            + "\n"
        )
        compare = subprocess.check_output(
            [
                ROOT / "target/release/emucap",
                "compare-instruction-campaigns",
                index,
                whole_index,
            ]
        )
        (out / "comparison.json").write_bytes(compare)
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
