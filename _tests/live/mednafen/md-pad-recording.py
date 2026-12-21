"""Independently replay saved MD six-button I/O intervals, including bit-level guest RAM proof."""

import argparse
import json
from pathlib import Path
import runpy
import subprocess
import sys

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port
from recording_copy import copy_recording

SAMPLE = "md_port0_transaction"
FENCE = "md_port0_transaction_fence"
FORMAT = "md_port0_poll_replay_v1"


def run(args, root, rom, save=None, plans=None, whole=False):
    root.mkdir()
    w = Witness(
        root,
        host_environment(
            args.binary,
            # Baseline, split and whole runs share the same private case directory.
            import_root=root.parent if save is not None else root,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(root / "home"),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="md",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
                execution_profile="repeatable",
            ),
        )
        verify_launch(launch, args.binary)
        if save is None:
            if args.start_frame:
                w.call("step", dict(unit="frames", count=args.start_frame))
            path = root / "origin.mcs"
            w.call("save_state", dict(path=str(path)))
            w.call("load_state", dict(path=str(path)))
            w.call("step", dict(unit="frames", count=1))
            first = w.call("get_state")["restored_first_dispatch"]
            save = dict(
                path=str(path),
                bytes=path.stat().st_size,
                sha256=file_digest(path),
                alignment=first["alignment"],
                alignment_frames=0,
            )

        def record(index, frames, plan, negative=False, override=None):
            status = w.call("status")
            assert status["recording_capability"]["poll_replay"] == FORMAT, status
            start = index == 0
            params = dict(
                frames=frames,
                origin="external_save_alignment" if start else "next_frame_boundary",
                output_root=str(root),
                require_repeatable=start,
                event_classes=[
                    "frame_boundary",
                    "md_cpu_instruction",
                    "md_save_instruction_fence" if start else "md_instruction_fence",
                    SAMPLE,
                    FENCE,
                    "frame_completed",
                ],
            )
            if start:
                params["save_start"] = save
            if plan is None:
                movie = root / f"neutral-{index}.movie"
                movie.write_text("".join(f"{i}:\n" for i in range(frames)))
                params["input_path"] = str(movie)
            else:
                params["poll_replay"] = dict(format=FORMAT, entries=plan)
            if override:
                params.update(override)
            result, err = w.call_result(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=status["capability_revision"],
                    arguments=params,
                ),
            )
            if negative:
                assert err or result.get("integrity") != "complete", result
                (root / f"reject-{negative}.json").write_text(
                    json.dumps(result, indent=2)
                )
                return
            assert not err and result["integrity"] == "complete", result
            path = Path(result["bundle_path"])
            verify_bundle_host(path, launch)
            ref = dict(bundle_path=str(path), manifest_sha256=result["manifest_sha256"])
            receipt = json.loads(
                subprocess.check_output(
                    [
                        args.bin / "emucap",
                        "verify-controller-polls",
                        path,
                        "--manifest-sha256",
                        ref["manifest_sha256"],
                    ]
                )
            )
            if plan is not None:
                external = root / f"plan-{index}.json"
                external.write_text(json.dumps(plan, indent=2))
                check = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-controller-polls",
                            path,
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                            "--expected-replay",
                            external,
                        ]
                    )
                )
                assert check["expected_replay_sha256"] == file_digest(external)
            (root / f"receipt-{index}.json").write_text(json.dumps(receipt, indent=2))
            events = [
                e
                for f in sorted((path / "events").glob("*.ndjson"))
                for l in f.open()
                if (e := json.loads(l))["class"] == SAMPLE
            ]
            words = [
                dict(
                    selector=e["payload"]["selector"],
                    controller_word=e["payload"]["applied_word"],
                )
                for e in events
                if e["payload"]["kind"] == 0
            ]
            assert receipt["polls"] == len(words) and receipt["replayed"] == (
                len(words) if plan is not None else 0
            )
            return ref, words

        refs = []
        observed = []
        for index, frames in enumerate([2] if whole else [1, 1]):
            plan = (
                None
                if plans is None
                else (plans[0] + plans[1] if whole else plans[index])
            )
            ref, words = record(index, frames, plan)
            refs.append(ref)
            observed.append(words)
        index = root / "campaign.ndjson"
        first_scope = json.loads(
            (Path(refs[0]["bundle_path"]) / "manifest.json").read_text()
        )["scope"]
        start = first_scope["f_start"]
        scope = dict(origin="external_save_alignment", f_start=start, f_end=start + 2)
        index.write_text("".join(json.dumps(r) + "\n" for r in [scope, *refs]))
        campaign = json.loads(
            subprocess.check_output(
                [args.bin / "emucap", "verify-instruction-campaign", index]
            )
        )
        (root / "campaign.json").write_text(json.dumps(campaign, indent=2))
        if not args.content:
            ram = w.call("read_memory", dict(memory_type="ram", address=0, length=8))[
                "hex"
            ].lower()
            assert ram == (
                "7e7d7e7e7d3f3330" if plans is not None else "7f7f7f7f7f3f3333"
            ), ram
        if plans and not whole:
            w.call("step", dict(unit="frames", count=1))
            record(1, 1, [], "orphan-continuation")
            altered = dict(
                save,
                alignment=dict(
                    save["alignment"], opcode=save["alignment"]["opcode"] ^ 1
                ),
            )
            record(0, 1, plans[0], "wrong-saved-opcode", {"save_start": altered})
            record(
                0, 1, plans[0], "reset", {"origin": "reset_release", "save_start": None}
            )
        if plans and not whole and plans[0]:
            wrong = [dict(x) for x in plans[0]]
            wrong[0]["selector"] ^= 1
            record(0, 1, wrong, "selector")
            record(0, 1, plans[0][:-1], "short")
            record(0, 1, plans[0] + [dict(plans[0][-1])], "long")
        return save, observed, campaign
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def reject_forged(executables, root, source):

    for name, field in (
        ("bus", "bus"),
        ("owner", "owner_ordinal"),
        ("elapsed", "elapsed"),
        ("poll-fence", "reads"),
    ):
        folder = root / ("forged-" + name) / source.name
        copy_recording(source, folder)
        manifest_path = folder / "manifest.json"
        m = json.loads(manifest_path.read_bytes())
        (member,) = [x for x in m["members"] if x["role"] == "events"]
        path = folder / member["path"]
        lines = path.read_bytes().splitlines(keepends=True)
        for idx, line in enumerate(lines):
            e = json.loads(line)
            p = e["payload"]
            selected = (
                name == "poll-fence" and e["class"] == FENCE and p["closing"]
            ) or (
                name != "poll-fence"
                and e["class"] == SAMPLE
                and p["kind"] == 0
                and p["timeout"] > 0
            )
            if selected:
                p[field] ^= 1
                lines[idx] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
                break
        else:
            raise AssertionError(name)
        path.write_bytes(b"".join(lines))
        member["sha256"] = file_digest(path)
        member["bytes"] = path.stat().st_size
        manifest_path.write_text(json.dumps(m, separators=(",", ":")))
        result = subprocess.run(
            [
                executables / "emucap",
                "verify-controller-polls",
                folder,
                "--manifest-sha256",
                file_digest(manifest_path),
            ],
            capture_output=True,
            text=True,
        )
        assert result.returncode and "MD" in result.stderr, (name, result.stderr)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--content", type=Path)
    p.add_argument("--start-frame", type=int, default=0)
    args = p.parse_args()
    root = args.output.resolve()
    root.mkdir()
    rom = args.content or root / "pad.bin"
    if not args.content:
        runpy.run_path(str(Path(__file__).with_name("md-pad-native.py")))["cartridge"](
            rom
        )
    save, plans, _ = run(args, root / "baseline", rom)
    if not args.content:
        assert [row["selector"] for row in plans[0]] == [
            3,
            3,
            7,
            7,
            8,
            0,
            0,
        ] and not plans[1], plans
        for row, word in zip(plans[0], [1, 2, 0x100, 0x200, 0, 0x400, 3], strict=True):
            row["controller_word"] = word
    assert any(plans), "choose a saved interval where the guest reads port A"
    (root / "plans.json").write_text(json.dumps(plans, indent=2))
    _, _, split = run(args, root / "split", rom, save, plans)
    _, _, whole = run(args, root / "whole", rom, save, plans, True)
    assert (
        split["controller_polls"] == whole["controller_polls"]
        and split["instruction_records"] == whole["instruction_records"]
    )
    compared = subprocess.check_output(
        [
            args.bin / "emucap",
            "compare-instruction-campaigns",
            root / "split/campaign.ndjson",
            root / "whole/campaign.ndjson",
        ]
    )
    (root / "comparison.json").write_bytes(compared)
    if not args.content:
        ref = json.loads((root / "split/campaign.ndjson").read_text().splitlines()[1])
        reject_forged(args.bin, root, Path(ref["bundle_path"]))
    print(
        json.dumps(
            dict(
                content_sha256=file_digest(rom),
                save_sha256=save["sha256"],
                polls=split["controller_polls"],
                instructions=split["instruction_records"],
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
