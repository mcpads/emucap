"""Compare PCE pad service and HuC6280 dispatch across split and whole recordings."""

import argparse
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
from pce_launch import launch_args
from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

POLL = "pce_controller_poll_with_cpu"
FENCE = "pce_controller_poll_fence"
FORMAT = "pce_port0_poll_replay_v1"


def reject_corrupt_polls(executables, root, source):
    for field in ("owner_ordinal", "physical", "value", "reads", "cd_attached", "tick"):
        bundle = root / ("altered-" + field) / source.name
        shutil.copytree(source, bundle)
        manifest = bundle / "manifest.json"
        m = json.loads(manifest.read_bytes())
        (member,) = [x for x in m["members"] if x["role"] == "events"]
        events = bundle / member["path"]
        lines = events.read_bytes().splitlines(keepends=True)
        for i, line in enumerate(lines):
            e = json.loads(line)
            payload = e["payload"]
            if field == "reads":
                if e["class"] != FENCE or not payload["closing"]:
                    continue
            elif e["class"] != POLL:
                continue
            if field == "tick":
                e["clock"]["tick"] += 1
            else:
                payload[field] = (
                    not payload[field] if field == "cd_attached" else payload[field] ^ 1
                )
            lines[i] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
            break
        else:
            raise AssertionError(field)
        events.write_bytes(b"".join(lines))
        m["counters"]["bytes"] += events.stat().st_size - member["bytes"]
        member.update(bytes=events.stat().st_size, sha256=file_digest(events))
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        rejected = subprocess.run(
            [
                executables / "emucap",
                "verify-controller-polls",
                bundle,
                "--manifest-sha256",
                file_digest(manifest),
            ],
            capture_output=True,
            text=True,
        )
        expected = (
            "clock regressed in domain pce.master_clock" if field == "tick" else "PCE"
        )
        assert rejected.returncode and expected in rejected.stderr, (
            field,
            rejected.stderr,
        )
        (bundle.parent / "rejection.txt").write_text(rejected.stderr)


def session(args, root, rom, plans=None, whole=False, tap=False, unowned=False):
    root.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(root / "home"),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_PCE_DIRECT_PAD="0" if tap else "1",
    )
    w = Witness(root, env, args.bin / "emucap-mcp")
    launch = None

    def cli(*a):
        return json.loads(subprocess.check_output([args.bin / "emucap", *a]))

    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                launch_args(w, root, rom), sound=False, display=False, start_frozen=True
            ),
        )
        verify_launch(launch, args.binary)
        bios = None
        if args.system_card:
            staged = Path(launch["emucap_home"]) / "firmware/syscard3.pce"
            bios = staged.read_bytes()
            assert bios == args.system_card.read_bytes()
        cap = w.call("status")["recording_capability"]
        ids = {c["id"] for c in cap["event_classes"]}
        if tap:
            assert POLL not in ids and not cap.get("poll_replay")
            return
        assert (
            cap["poll_replay"] == FORMAT
            and POLL in ids
            and not cap.get("repeatability")
        )
        if args.boot_run_frame is not None:
            assert (
                args.content
                and args.boot_run_frame > 0
                and args.start_frame > args.boot_run_frame + 4
            )
            w.call("step", dict(unit="frames", count=args.boot_run_frame))
            w.call("tap", dict(buttons=["run"], press_frames=2, after_frames=2))
            w.call(
                "step",
                dict(unit="frames", count=args.start_frame - args.boot_run_frame - 4),
            )
        elif args.start_frame:
            w.call("step", dict(unit="frames", count=args.start_frame))

        def record(frames, origin, plan, negative=None):
            params = dict(
                output_root=str(root),
                frames=frames,
                origin=origin,
                event_classes=[
                    "frame_boundary",
                    "pce_instruction_fence",
                    "pce_cpu_instruction",
                    POLL,
                    FENCE,
                    "frame_completed",
                ],
            )
            if plan is not None:
                params["poll_replay"] = dict(format=FORMAT, entries=plan)
            status = w.call("status")
            rec, err = w.call_result(
                "debug",
                dict(
                    operation="record_window",
                    arguments=params,
                    known_capability_revision=status["capability_revision"],
                ),
            )
            if negative:
                assert (
                    not err
                    and rec["integrity"] == "unverifiable"
                    and rec["execution_outcome"] == "adapter_error"
                ), rec
                reason = json.loads(
                    (Path(rec["bundle_path"]) / "manifest.json").read_bytes()
                )["terminal"]["reason"]
                reasons = {
                    "unowned-opcode": "lacks an exact active CPU data-read owner",
                    "selector": "selector or length differs",
                    "short": "selector or length differs",
                    "long": "coverage or plan changed",
                }
                assert reasons[negative] in reason, reason
                (root / ("reject-" + negative + ".json")).write_text(
                    json.dumps(rec, indent=2)
                )
                return
            assert not err and rec.get("integrity") == "complete", rec
            path = Path(rec["bundle_path"])
            verify_bundle_host(path, launch)
            request = [
                "verify-controller-polls",
                path,
                "--manifest-sha256",
                rec["manifest_sha256"],
            ]
            if plan is not None:
                f = root / (path.name + ".plan.json")
                f.write_text(json.dumps(plan))
                request.extend(["--expected-replay", f])
            proof = cli(*request)
            (root / (path.name + ".receipt.json")).write_text(
                json.dumps(proof, indent=2)
            )
            words = []
            owner = None
            sites = set()
            cd_ram_ops = 0
            for member in sorted((path / "events").glob("*.ndjson")):
                with member.open() as stream:
                    for line in stream:
                        e = json.loads(line)
                        row = e["payload"]
                        if e["class"] == "pce_cpu_instruction":
                            owner = row
                            if (
                                args.boot_run_frame is not None
                                and 0x68 <= row[f"mpr{row['pc'] >> 13}"] <= 0x87
                            ):
                                cd_ram_ops += 1
                        if e["class"] != POLL:
                            continue
                        words.append(
                            dict(
                                selector=row["selector"],
                                controller_word=row["applied_word"],
                            )
                        )
                        if bios is not None:
                            assert owner["ordinal"] == row["owner_ordinal"]
                            pc = owner["pc"]
                            offset = (owner[f"mpr{pc >> 13}"] << 13) | (pc & 0x1FFF)
                            assert owner["opcode"] == 0xAD and bios[
                                offset : offset + 3
                            ] == b"\xad" + row["logical"].to_bytes(2, "little")
                            sites.add(offset)
            if bios is not None:
                if args.boot_run_frame is not None:
                    assert cd_ram_ops, "expected active CD RAM instructions after RUN"
                (root / (path.name + ".firmware.json")).write_text(
                    json.dumps(
                        dict(
                            sha256=file_digest(args.system_card),
                            offsets=sorted(sites),
                            cd_ram_dispatches=cd_ram_ops,
                        )
                    )
                )
            assert proof["polls"] == len(words) and proof["replayed"] == (
                len(words) if plan is not None else 0
            )
            return (
                dict(bundle_path=str(path), manifest_sha256=rec["manifest_sha256"]),
                words,
                proof,
            )

        origin = "next_frame_boundary" if args.content else "reset_release"
        if unowned:
            record(1, origin, None, "unowned-opcode")
            return
        refs = []
        rows = []
        proofs = []
        for i, n in enumerate(([2] if whole else [1, 1])):
            plan = (
                None if plans is None else (plans[0] + plans[1] if whole else plans[i])
            )
            ref, words, proof = record(
                n, origin if not i else "next_frame_boundary", plan
            )
            refs.append(ref)
            rows.append(words)
            proofs.append(proof)
        if not args.content:
            ram = w.call("read_memory", dict(memory_type="ram", address=0, length=7))[
                "hex"
            ].lower()
            assert ram == ("bebdbebdbbbb00" if plans else "bfbfbfbfbfbf00"), ram
        scope = dict(
            origin=origin, f_start=proofs[0]["f_start"], f_end=proofs[-1]["f_end"]
        )
        index = root / "campaign.ndjson"
        index.write_text("".join(json.dumps(x) + "\n" for x in [scope, *refs]))
        c = cli("verify-instruction-campaign", index)
        (root / "campaign.json").write_text(json.dumps(c, indent=2))
        if not args.content and plans and not whole:
            reject_corrupt_polls(args.bin, root, Path(refs[0]["bundle_path"]))
            wrong = [dict(x) for x in plans[0]]
            wrong[0]["selector"] ^= 1
            record(1, "reset_release", wrong, "selector")
            record(1, "reset_release", plans[0][:-1], "short")
            record(1, "reset_release", plans[0] + [plans[0][-1]], "long")
        return rows, c
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--content", type=Path)
    p.add_argument(
        "--system-card",
        type=Path,
        help="check all poll owners against this staged System Card image",
    )
    p.add_argument(
        "--boot-run-frame",
        type=int,
        help="pulse RUN for two frames before the declared CD recording start",
    )
    p.add_argument("--start-frame", type=int, default=0)
    a = p.parse_args()
    root = a.output.resolve()
    root.mkdir()
    rom = a.content or root / "probe.pce"
    if not a.content:
        make = runpy.run_path(str(Path(__file__).with_name("pce-poll-native.py")))[
            "cartridge"
        ]
        make(rom)
        unowned = root / "unowned.pce"
        make(unowned, True)
        session(a, root / "multitap", rom, tap=True)
        session(a, root / "unowned", unowned, unowned=True)
    rows, _ = session(a, root / "observation", rom)
    if not a.content:
        assert [x["selector"] for x in rows[0]] == [0, 0, 1, 1, 2, 3] and not rows[1]
        for x, word in zip(rows[0], [1, 2, 0x10, 0x20, 4, 0x40], strict=True):
            x["controller_word"] = word
    assert any(rows), "choose an interval with guest port reads"
    (root / "plans.json").write_text(json.dumps(rows, indent=2))
    session(a, root / "split", rom, rows)
    session(a, root / "whole", rom, rows, True)
    cmp = json.loads(
        subprocess.check_output(
            [
                a.bin / "emucap",
                "compare-instruction-campaigns",
                root / "split/campaign.ndjson",
                root / "whole/campaign.ndjson",
            ]
        )
    )
    (root / "comparison.json").write_text(json.dumps(cmp, indent=2))
    print(
        json.dumps(
            dict(
                dispatch_sha256=cmp["dispatch_sha256"],
                replayed=cmp["first"]["controller_polls"],
                instructions=cmp["first"]["instruction_records"],
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
