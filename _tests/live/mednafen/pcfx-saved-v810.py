#!/usr/bin/env python3
"""Compare the first consumed V810 opcode on the source, calibration and archive launches."""

import argparse
import hashlib
import os
from contextlib import contextmanager
from copy import deepcopy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)
from state_sections import StateSections
from saturn_save_negative import rehashed

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from observation_speed import ROOT, Witness, free_port, warmup
from recording_copy import copy_recording

spec = importlib.util.spec_from_file_location(
    "pcfx_fixture", HERE / "pcfx-instruction-recording.py"
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


@contextmanager
def launch(args, temp):
    temp.mkdir()
    # Each phase owns a different runtime under the same temporary case.
    env = host_environment(
        args.binary,
        import_root=temp.parent,
        export_root=temp.parent,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(temp / "home"),
        EMUCAP_PCFX_BIOS=str(args.bios),
        EMUCAP_MEDNAFEN_FIRMWARE=str(args.bios.parent),
    )
    w = Witness(temp, env, args.bin / "emucap-mcp")
    try:
        w.process.initialize()
        if args.mode == "playlist":
            plan = w.call(
                "launch_plan", dict(system="pcfx", content_path=str(args.cue))
            )
            for names in [[args.member[0]], args.member]:
                then = plan["next_action"]["then_call"]
                assert sorted(
                    then["arguments"]["indirect_media_approval"]["members"]
                ) == sorted(names)
                plan = w.call(then["tool"], then["arguments"])
            assert plan["ready_to_launch"], plan
            host = w.call(
                "launch",
                dict(
                    plan["preferred_launcher"]["args"],
                    start_frozen=True,
                    sound=False,
                    display=False,
                ),
            )
        else:
            host = w.launch_frozen("pcfx", args.cue, media_members=args.member)
        try:
            verify_launch(host, args.binary)
            yield w, host
        finally:
            w.call("stop", {"launch_id": host["launch_id"]})
    finally:
        w.process.close()


def advance(w, count=1):
    assert w.call("step", {"unit": "frames", "count": count})["status"] == "completed"


def first(w, key):
    for i in range(8):
        advance(w)
        state = w.call("get_state")
        if key in state:
            return state[key], i + 1
    raise AssertionError("no V810 dispatch observed in eight fields")


def debug(w, op, arguments, reject=False):
    params = dict(
        operation=op,
        arguments=arguments,
        known_capability_revision=w.call("status")["capability_revision"],
    )
    if reject:
        result, failed = w.call_result("debug", params)
        assert failed, result
        return str(result)
    return w.call("debug", params)


def cli(a, *args):
    return json.loads(subprocess.check_output([a.bin / "emucap", *map(str, args)]))


def reject_reused_launch(a, bundle, temp, launch_id):
    with tempfile.TemporaryDirectory(dir=temp) as folder:
        duplicate = Path(folder) / bundle.name
        copy_recording(bundle, duplicate)
        manifest = duplicate / "manifest.json"
        data = json.loads(manifest.read_bytes())
        data["runtime"]["launch_id"] = launch_id
        blob = json.dumps(data, separators=(",", ":")).encode()
        manifest.write_bytes(blob)
        failed = subprocess.run(
            [
                a.bin / "emucap",
                "verify-instruction-trace",
                duplicate,
                "--manifest-sha256",
                hashlib.sha256(blob).hexdigest(),
            ],
            capture_output=True,
            text=True,
        )
        assert failed.returncode and (
            "save" in failed.stderr.lower() or "launch" in failed.stderr.lower()
        ), failed.stderr


def verify(a, temp):
    if not a.cue:
        a.cue, a.member = fixture.write_disc(temp, a.accurate)
    if a.mode == "playlist":
        playlist = temp / "unqualified.m3u"
        playlist.write_text(a.cue.name + "\n")
        a.member = [a.cue.name, *a.member]
        a.cue = playlist
        with launch(a, temp / "playlist") as (w, host):
            status = w.call("status")
            caps = status["recording_capability"]
            methods = status["methods"]
            assert "calibrate_saved_dispatch" not in methods
            assert "external_save_alignment" not in caps["origins"]
            assert "pcfx_instruction_fence" in {c["id"] for c in caps["event_classes"]}
            return dict(
                binary=host["host_build"]["binary_sha256"],
                origins=caps["origins"],
                calibration=False,
            )
    pending, source, final = (
        temp / name for name in ("frame.mcs", "source.mcs", "calibrated.mcs")
    )

    def seal(w, src, dest, reject=False):
        return debug(
            w,
            "calibrate_saved_dispatch",
            dict(path=str(src), output_path=str(dest)),
            reject,
        )

    with launch(a, temp / "source") as (w, host):
        w.speed({"mode": "unlimited"})
        warmup(w, w.call("status"), a.warmup)
        if a.mode != "ordinary":
            base = temp / "base.mcs"
            w.call("save_state", dict(path=str(base)))
            bit = temp / "bitstring.mcs"
            fixture.bitstring_state(base, bit)
            patched = temp / "injected.mcs"
            if a.mode == "irq":
                fixture.pending_irq_state(bit, patched)
            elif a.mode == "halt":
                st = StateSections(bit.read_bytes())
                st.sections["V810"]["Halted"] = (1).to_bytes(
                    len(st.sections["V810"]["Halted"]), "little"
                )
                patched.write_bytes(st.encode())
            else:
                patched = bit
            w.call("load_state", dict(path=str(patched)))
            if a.mode == "deferred":
                advance(w, 3)
        w.call("save_state", dict(path=str(pending)))
        st = StateSections(pending.read_bytes())
        assert st.history[:8] == b"ECHFXFRM"
        seal(w, pending, source, True)
        if a.mode == "halt":
            advance(w, 2)
            assert "saved_next_v810_dispatch" not in w.call("get_state")
            return {"halt_empty_fields": 2, "rejected": seal(w, pending, source, True)}
        original, fields = first(w, "saved_next_v810_dispatch")
        expected = original["alignment"]
        assert expected["save_sha256"] == file_digest(pending) and expected[
            "bios_sha256"
        ] == file_digest(a.bios)
        assert (
            expected["clock_delta"] == original["clock_tick"] - original["opening_tick"]
        )
        assert expected["host_sha256"] == host["host_build"]["binary_sha256"]
        assert (
            expected["accurate"] == a.accurate
            and len(expected["r"]) == 32
            and expected["r"][0] == 0
        )
        if a.mode == "irq":
            assert expected["pc"] == 0xFFFFFE80 and expected["eipc"] == fixture.ENTRY, (
                expected
            )
        if a.mode == "deferred":
            assert int.from_bytes(st.sections["V810"]["in_bstr"], "little") != 0
            assert (
                fields >= 2
                and expected["clock_delta"] > 0
                and expected["pc"] == fixture.ENTRY + 2
            )
            assert expected["opcode"] == 0x6800 and expected["r"][28] == 0
        if a.mode == "bitstring":
            assert expected["pc"] == fixture.ENTRY and expected["opcode"] == 0x7C0B
        seal(w, pending, source)
    with launch(a, temp / "calibration") as (w, cal):
        assert host["launch_id"] != cal["launch_id"]
        w.call("load_state", dict(path=str(source)))
        restored, restored_fields = first(w, "restored_first_dispatch")
        assert fields == restored_fields and restored["ordinal"] == 0
        assert restored["opening_tick"] == expected["restored_opening_tick"]
        independently = restored["alignment"].copy()
        assert independently["save_sha256"] == file_digest(source)
        independently.update(
            save_sha256=expected["save_sha256"], save_bytes=expected["save_bytes"]
        )
        assert independently == expected
        seal(w, source, final)
        if a.mode == "irq":
            # Repackage the same genuine snapshot with a forged source first PC.
            # Independent observation must still reach the actual interrupt vector.
            data = source.read_bytes()
            n = int.from_bytes(data[8:12], "little")
            marker = json.loads(data[12 : 12 + n])
            marker["first"]["pc"] = fixture.ENTRY
            forged_header = json.dumps(marker, separators=(",", ":")).encode()
            forged = temp / "different-source.mcs"
            forged.write_bytes(
                data[:8]
                + len(forged_header).to_bytes(4, "little")
                + forged_header
                + data[12 + n :]
            )
            w.call("load_state", dict(path=str(forged)))
            first(w, "restored_first_dispatch")
            denied = seal(w, forged, temp / "mismatched-calibration.mcs", True)
            assert "disagree" in denied, denied

    declaration = cli(a, "inspect-pcfx-save", final)
    expected.update(save_sha256=file_digest(final), save_bytes=final.stat().st_size)
    assert declaration["alignment"] == expected
    results = {}
    controls = []
    split = [fields] + [1] * (a.frames - 1)
    for name, parts in [("split", split), ("whole", [sum(split)])]:
        root = temp / name
        with launch(a, root) as (w, record):
            assert record["launch_id"] not in (host["launch_id"], cal["launch_id"])
            refs = []
            checks = []
            scopes = []
            for index, frames in enumerate(parts):
                opts = dict(
                    origin="next_frame_boundary"
                    if index
                    else "external_save_alignment",
                    frames=frames,
                    output_root=str(root),
                    limits=dict(
                        max_host_ms=w.call("status")["recording_capability"]["limits"][
                            "max_host_ms"
                        ]
                    ),
                    event_classes=[
                        "frame_boundary",
                        "pcfx_cpu_instruction",
                        "pcfx_instruction_fence" if index else "pcfx_v810_save_fence",
                        "frame_completed",
                    ],
                )
                if not index:
                    opts["save_start"] = declaration
                    if name == "split":
                        forged = deepcopy(opts)
                        forged["save_start"]["alignment"]["eipc"] ^= 2
                        before = w.call("get_state")
                        debug(w, "record_window", forged, True)
                        assert before == w.call("get_state")
                if not index:
                    first_opts = opts
                result = debug(w, "record_window", opts)
                assert result["integrity"] == "complete" and result["dropped"] == 0, (
                    result
                )
                bundle = Path(result["bundle_path"])
                verify_bundle_host(bundle, record)
                if a.mode == "irq" and name == "split" and not index:
                    for label, previous in [
                        ("source-launch", host),
                        ("calibration-launch", cal),
                    ]:
                        reject_reused_launch(a, bundle, temp, previous["launch_id"])
                        controls.append(label)
                    for label in ("first-register", "opening-graph", "closing-graph"):
                        rehashed(
                            a,
                            bundle,
                            temp,
                            label,
                            instruction="pcfx_cpu_instruction",
                            fence="pcfx_v810_save_fence",
                        )
                        controls.append(label)
                proof = cli(
                    a,
                    "verify-instruction-trace",
                    bundle,
                    "--manifest-sha256",
                    result["manifest_sha256"],
                )
                man = json.loads((bundle / "manifest.json").read_text())
                scopes.append(man["scope"])
                checks.append(proof["instruction_records"])
                refs.append({k: result[k] for k in ("bundle_path", "manifest_sha256")})
            if a.mode == "deferred" and name == "split":
                short = deepcopy(first_opts)
                short["frames"] = fields - 1
                partial, failed = w.call_result(
                    "debug",
                    dict(
                        operation="record_window",
                        arguments=short,
                        known_capability_revision=w.call("status")[
                            "capability_revision"
                        ],
                    ),
                )
                assert failed or partial["integrity"] != "complete", partial
            campaign = root / "campaign.jsonl"
            header = dict(
                origin="external_save_alignment",
                f_start=scopes[0]["f_start"],
                f_end=scopes[-1]["f_end"],
            )
            campaign.write_text(
                "".join(json.dumps(row) + "\n" for row in [header, *refs])
            )
            results[name] = dict(index=campaign, records=checks)
    cmp = cli(
        a,
        "compare-instruction-campaigns",
        results["split"].pop("index"),
        results["whole"].pop("index"),
    )
    return dict(
        first=expected,
        source_dispatch_ordinal=original["ordinal"],
        fields_until_first=fields,
        launches=[host["launch_id"], cal["launch_id"]],
        comparison=cmp["dispatch_sha256"],
        captures=results,
        rehashed_rejections=controls,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    for arg in ("output", "bin", "bios"):
        p.add_argument("--" + arg, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--cue", type=Path)
    p.add_argument("--member", action="append", default=[])
    p.add_argument("--warmup", type=int, default=1)
    p.add_argument("--frames", type=int, choices=(1, 2), default=1)
    p.add_argument(
        "--mode",
        choices=("ordinary", "irq", "bitstring", "halt", "deferred", "playlist"),
        default="ordinary",
    )
    p.add_argument("--accurate", action="store_true")
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="pcfx-v810-saved-") as temp:
        result = verify(a, Path(temp))
    a.output.parent.mkdir(parents=True, exist_ok=True)
    a.output.write_text(json.dumps(result, indent=2) + "\n")
