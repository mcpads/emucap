#!/usr/bin/env python3
"""Bind a declared port-zero replay inside the native reset callback, then continue."""

import argparse
import hashlib
import importlib
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

CLASSES = [
    "frame_boundary",
    "snes_cpu_dispatch",
    "snes_instruction_counter_fence",
    "snes_controller_poll_with_cpu",
    "snes_controller_poll_fence",
    "frame_completed",
]


def plan(bits):
    return {
        "format": "snes_port0_poll_replay_v1",
        "entries": [dict(selector=0x4016, controller_word=x) for x in bits],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native-context", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--repeatable", action="store_true")
    args = parser.parse_args()
    classes = CLASSES + (["mesen_controller_poll_context"] if args.native_context else [])
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rom = out / "poll.sfc"
    importlib.import_module("snes-poll-recording").fixture(rom)
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=os.getenv("EMUCAP_REPO_ROOT", str(ROOT)),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
    )
    if args.binary:
        env["MESEN_BIN"] = str(args.binary.resolve())
    else:
        env.pop("MESEN_BIN", None)
    w = Witness(out, env)
    launch = None

    def debug(op, arguments, *, error=False):
        return w.call(
            "debug",
            dict(
                operation=op,
                known_capability_revision=w.call("status")["capability_revision"],
                arguments=arguments,
            ),
            error=error,
        )

    def capture(origin, words=None, *, error=False):
        spec = dict(
            origin=origin, frames=1, event_classes=classes, output_root=str(out)
        )
        if words is not None:
            spec.update(poll_replay=words, require_repeatable=args.repeatable)
        return debug("record_window", spec, error=error)

    def verify(ref, check=True):
        return subprocess.run(
            [
                ROOT / "target/release/emucap",
                "verify-snes-controller-polls",
                ref["bundle_path"],
                "--manifest-sha256",
                ref["manifest_sha256"],
            ],
            capture_output=True,
            check=check,
        )

    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.launch_frozen(
            "snes", rom, execution_profile="repeatable" if args.repeatable else None
        )
        bad = plan([1])
        bad["entries"][0]["selector"] = 0x4017
        assert (
            "1024 valid port-zero words"
            in capture("reset_release", bad, error=True)["error"]["message"]
        )
        assert (
            "1024 valid port-zero words"
            in capture("reset_release", plan([1] * 1025), error=True)["error"][
                "message"
            ]
        )
        pre = debug("read_input_polls", {})
        debug(
            "queue_input_poll_replay",
            dict(
                generation=pre["generation"],
                clock_epoch=pre["clock_epoch"],
                after_sequence=pre["last_sequence"],
                entries=plan([1])["entries"],
            ),
        )
        busy = capture("reset_release", plan([1, 0]), error=True)
        assert "cancel the pre-existing controller replay" in busy["error"]["message"], (
            busy
        )
        debug(
            "queue_input_poll_replay",
            dict(
                generation=pre["generation"],
                clock_epoch=pre["clock_epoch"],
                after_sequence=pre["last_sequence"],
                entries=[],
            ),
        )
        ref = capture("reset_release", plan([1, 0]))
        receipt = json.loads(verify(ref).stdout)
        assert (
            receipt["clock_epoch"] != pre["clock_epoch"]
            and receipt["polls"] == receipt["replayed"] == 2
        )
        assert (
            receipt["declared_poll_replay_sha256"]
            == hashlib.sha256(
                json.dumps(plan([1, 0]), separators=(",", ":")).encode()
            ).hexdigest()
        )
        first = w.call(
            "read_memory", dict(memory_type="snesMemory", address=0x10, length=2)
        )
        assert first["hex"] == "0100", first
        member = Path(ref["bundle_path"])
        manifest = json.loads((member / "manifest.json").read_bytes())
        forged = out / "forged" / member.name
        shutil.copytree(member, forged)
        mutated = dict(
            manifest, request=dict(manifest["request"], poll_replay=plan([0, 1]))
        )
        raw = json.dumps(mutated, separators=(",", ":")).encode()
        (forged / "manifest.json").write_bytes(raw)
        rejected = verify(
            dict(
                bundle_path=str(forged), manifest_sha256=hashlib.sha256(raw).hexdigest()
            ),
            False,
        )
        assert (
            rejected.returncode
            and b"supplied replay differs from expected plan" in rejected.stderr
        ), rejected
        events = next(
            item["path"] for item in manifest["members"] if item["role"] == "events"
        )
        cpu = next(
            row
            for line in (member / events).open()
            if (row := json.loads(line))["class"] == "snes_cpu_dispatch"
        )
        assert cpu["payload"]["pc"] == 0x8000 and cpu["payload"]["opcode"] == 0x78, cpu
        now = debug("read_input_polls", {})
        debug(
            "queue_input_poll_replay",
            dict(
                generation=now["generation"],
                clock_epoch=now["clock_epoch"],
                after_sequence=now["last_sequence"],
                entries=plan([0, 1])["entries"],
            ),
        )
        continuation = capture("next_frame_boundary")
        next_receipt = json.loads(verify(continuation).stdout)
        assert next_receipt["opening_native_count"] == receipt["closing_native_count"]
        assert next_receipt["opening_tick"] == receipt["closing_tick"]
        assert next_receipt["first_cpu_ordinal"] == receipt["end_cpu_ordinal_exclusive"]
        assert next_receipt["clock_epoch"] == receipt["clock_epoch"]
        assert (
            w.call(
                "read_memory", dict(memory_type="snesMemory", address=0x10, length=2)
            )["hex"]
            == "0001"
        )
        failed = []
        for bits in ([1], [1, 0, 1], []):
            bad_ref = capture("reset_release", plan(bits))
            assert (
                bad_ref["integrity"] == "unverifiable"
                and verify(bad_ref, False).returncode
            )
            assert debug("read_input_polls", {})["replay_remaining"] == 0
            failed.append(bad_ref)
        w.call("stop", dict(launch_id=launch["launch_id"]))
        launch = None
        quiet = out / "no-latches.sfc"
        data = bytearray(rom.read_bytes())
        # Clear NMI enable in the reset handler. WAI then spans a full native frame.
        assert data[2:4] == bytes.fromhex("a980")
        data[3] = 0
        data[0x7FDC:0x7FE0] = bytes.fromhex("ffff0000")
        checksum = sum(data) & 0xFFFF
        data[0x7FDC:0x7FE0] = (checksum ^ 65535).to_bytes(
            2, "little"
        ) + checksum.to_bytes(2, "little")
        quiet.write_bytes(data)
        launch = w.launch_frozen(
            "snes", quiet, execution_profile="repeatable" if args.repeatable else None
        )
        silent = capture("reset_release", plan([]))
        silent_receipt = json.loads(verify(silent).stdout)
        assert silent_receipt["polls"] == silent_receipt["replayed"] == 0
        assert (
            silent_receipt["opening_native_count"]
            == silent_receipt["closing_native_count"]
        )
        assert (
            silent_receipt["end_cpu_ordinal_exclusive"]
            > silent_receipt["first_cpu_ordinal"]
        )
        (out / "results.json").write_text(
            json.dumps(
                dict(
                    reset=ref,
                    receipt=receipt,
                    first_cpu=cpu,
                    continuation=continuation,
                    next_receipt=next_receipt,
                    failed=failed,
                    silent=silent,
                    silent_receipt=silent_receipt,
                ),
                indent=2,
            )
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    main()
