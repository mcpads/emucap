"""Verify the restored HuCard opcode, register banks and independently replayed direct-pad reads."""

import argparse
import hashlib
import json
from pathlib import Path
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

SAMPLE = "pce_controller_poll_with_cpu"
FENCE = "pce_controller_poll_fence"
FORMAT = "pce_port0_poll_replay_v1"


def run(args, root, rom, save=None, plans=None, whole=False, tap=False):
    root.mkdir()
    w = Witness(
        root,
        host_environment(
            args.binary,
            # Baseline, split and whole runs share the same private case directory.
            import_root=root.parent if save is not None else root,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_PCE_DIRECT_PAD="0" if tap else "1",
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
                system="pce",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, args.binary)
        if tap:
            cap = w.call("status")["recording_capability"]
            assert "external_save_alignment" not in cap["origins"]
            w.call("step", dict(unit="frames", count=4))
            path = root / "tap.mcs"
            w.call("save_state", dict(path=str(path)))
            native = path.read_bytes()
            off = int.from_bytes(native[20:24], "little") & 0x7FFFFFFF
            assert native[off : off + 8] == b"ECHSTATE"
            w.call("load_state", dict(path=str(path)))
            w.call("step", dict(unit="frames", count=1))
            assert w.call("get_state").get("restored_first_dispatch") is None
            return
        if save is None:
            if args.start_frame:
                w.call("step", dict(unit="frames", count=args.start_frame))
            path = root / "origin.mcs"
            w.call("save_state", dict(path=str(path)))
            w.call("load_state", dict(path=str(path)))
            assert w.call("get_state").get("restored_first_dispatch") is None
            w.call("step", dict(unit="frames", count=1))
            first = w.call("get_state")["restored_first_dispatch"]
            assert first["ordinal"] == 0 and first["alignment"][
                "save_sha256"
            ] == file_digest(path)
            assert first["alignment"]["content_sha256"] == file_digest(rom)
            assert (
                first["alignment"]["content_md5"]
                == w.call("get_rom_info")["content_md5"]
            )
            assert first["alignment"]["physical"] == (
                first["alignment"]["mpr"][first["alignment"]["pc"] >> 13] << 13
            ) | (first["alignment"]["pc"] & 0x1FFF)
            if not args.content:
                assert (
                    rom.read_bytes()[first["alignment"]["physical"]]
                    == first["alignment"]["opcode"]
                    == 0xCA
                )
            assert b"ECHPCFRM" in path.read_bytes()
            (root / "discovery.json").write_text(json.dumps(first, indent=2))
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
                event_classes=[
                    "frame_boundary",
                    "pce_cpu_instruction",
                    "pce_save_instruction_fence" if start else "pce_instruction_fence",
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
                if err:
                    reason = result["error"]["message"]
                    assert (
                        "save" in reason or "HuCard" in reason or "HuC6280" in reason
                    ), reason
                else:
                    assert (
                        result["integrity"] == "unverifiable"
                        and result["execution_outcome"] == "adapter_error"
                    ), result
                    manifest = json.loads(
                        (Path(result["bundle_path"]) / "manifest.json").read_bytes()
                    )
                    reason = manifest["terminal"]["reason"]
                    assert any(
                        s in reason
                        for s in (
                            "first native HuC6280 dispatch",
                            "selector or length",
                            "coverage or plan",
                        )
                    ), reason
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
            ram = w.call("read_memory", dict(memory_type="ram", address=0, length=2))[
                "hex"
            ].lower()
            assert ram == ("bebd" if plans else "bfbf"), ram
        if plans and not whole:
            import copy

            for field in (
                "opcode",
                "pc",
                "clock_tick",
                "x",
                "speed",
                "mpr",
                "content_sha256",
                "save_sha256",
            ):
                altered = copy.deepcopy(save)
                a = altered["alignment"]
                if field == "mpr":
                    # Change an inactive page without making the declared PC's mapping invalid.
                    a[field][(1 + (a["pc"] >> 13)) % 8] ^= 1
                elif field.endswith("sha256"):
                    a[field] = "0" * 64
                else:
                    a[field] ^= 1
                record(0, 1, plans[0], "wrong-" + field, {"save_start": altered})
        if plans and not whole:
            source = Path(save["path"]).read_bytes()
            native_size = int.from_bytes(source[20:24], "little") & 0x7FFFFFFF
            for name in ("unmarked", "truncated", "foreign-cartridge"):
                candidate = bytearray(source)
                if name == "unmarked":
                    candidate = candidate[:native_size]
                elif name == "truncated":
                    candidate = candidate[:-1]
                else:
                    candidate[native_size + 72] ^= 1
                    candidate[-32:] = hashlib.sha256(candidate[:-32]).digest()
                wrong_file = root / (name + ".mcs")
                wrong_file.write_bytes(candidate)
                sha = file_digest(wrong_file)
                changed = dict(
                    save,
                    path=str(wrong_file),
                    bytes=len(candidate),
                    sha256=sha,
                    alignment=dict(save["alignment"], save_sha256=sha),
                )
                record(0, 1, plans[0], name, {"save_start": changed})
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


def cartridge(path):
    rom = bytearray(32768)
    # Page 0 is physical FF (I/O); page 1 is F8 (RAM).
    code = bytearray.fromhex("a9ff 5301 a9f8 5302")
    loop = len(code)
    code.extend(bytes.fromhex("a900 8d0010 ad0010 8d0020 ad0010 8d0120"))
    # Leave plenty of space between pairs so both complete in most frames.
    code.extend(bytes.fromhex("a008 a200 ca d0fd 88 d0f8"))
    code.extend([0x4C, loop, 0xE0])
    rom[: len(code)] = code
    rom[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(rom)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--content", type=Path)
    p.add_argument("--start-frame", type=int, default=4)
    args = p.parse_args()
    root = args.output.resolve()
    root.mkdir()
    rom = args.content or root / "pad.pce"
    if not args.content:
        cartridge(rom)
        run(args, root / "multitap", rom, tap=True)
    save, plans, _ = run(args, root / "baseline", rom)
    if not args.content:
        assert all(len(part) >= 2 for part in plans) and all(
            row["selector"] == 0 for part in plans for row in part
        )
        for i, row in enumerate(r for part in plans for r in part):
            row["controller_word"] = 1 if i % 2 == 0 else 2
    assert any(plans), "choose a saved interval where the guest reads port zero"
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
    bundle = Path(
        json.loads((root / "split/campaign.ndjson").read_text().splitlines()[1])[
            "bundle_path"
        ]
    )
    for field in ("mpr7", "save_bytes", "clock"):
        altered = root / ("forged-" + field) / bundle.name
        copy_recording(bundle, altered)
        mf = altered / "manifest.json"
        m = json.loads(mf.read_bytes())
        member = next(x for x in m["members"] if x["role"] == "events")
        events = altered / member["path"]
        rows = events.read_bytes().splitlines(keepends=True)
        for i, line in enumerate(rows):
            e = json.loads(line)
            if field in ("save_bytes", "clock"):
                if (
                    e["class"] != "pce_save_instruction_fence"
                    or e["payload"]["closing"]
                ):
                    continue
                if field == "clock":
                    e["clock"]["tick"] -= 1
                else:
                    e["payload"][field] ^= 1
            else:
                if e["class"] != "pce_cpu_instruction":
                    continue
                e["payload"][field] ^= 1
            rows[i] = json.dumps(e, separators=(",", ":")).encode() + b"\n"
            break
        else:
            raise AssertionError(field)
        events.write_bytes(b"".join(rows))
        m["counters"]["bytes"] += events.stat().st_size - member["bytes"]
        member.update(bytes=events.stat().st_size, sha256=file_digest(events))
        mf.write_text(json.dumps(m, separators=(",", ":")))
        proc = subprocess.run(
            [
                args.bin / "emucap",
                "verify-controller-polls",
                altered,
                "--manifest-sha256",
                file_digest(mf),
            ],
            capture_output=True,
            text=True,
        )
        assert proc.returncode and ("save" in proc.stderr.lower()), proc.stderr
        (altered.parent / "rejection.txt").write_text(proc.stderr)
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
