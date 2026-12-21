"""Exercise frame-owned MD snapshots, actual first 68000 dispatch, and immediate continuation."""

import argparse
import hashlib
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

OP = "md_cpu_instruction"
FENCE = "md_save_instruction_fence"


def trajectory(paths):
    digest = hashlib.sha256()
    fences = []
    count = 0
    first = None
    for path in paths:
        for f in sorted((path / "events").glob("*.ndjson")):
            with f.open() as lines:
                for event in map(json.loads, lines):
                    p, tick = event["payload"], event["clock"]["tick"]
                    if event["class"] in (FENCE, "md_instruction_fence"):
                        fences.append(dict(tick=tick, **p))
                    elif event["class"] == OP:
                        if first is None:
                            first = dict(tick=tick, **p)
                        assert p["ordinal"] == count
                        p.pop("epoch")
                        digest.update(
                            json.dumps(
                                [tick, p], sort_keys=True, separators=(",", ":")
                            ).encode()
                            + b"\n"
                        )
                        count += 1
    return dict(rows=count, digest=digest.hexdigest(), first=first, fences=fences)


def reject_forged_anchor(executables, out, source):
    for label in ("opening-sha", "closing-sha", "first-register"):
        target = out / ("wrong-" + label) / source.name
        copy_recording(source, target)
        member_path = target / "manifest.json"
        manifest = json.loads(member_path.read_bytes())
        changed = False
        for member in manifest["members"]:
            if member["role"] != "events":
                continue
            path = target / member["path"]
            lines = path.read_bytes().splitlines(keepends=True)
            for i, line in enumerate(lines):
                event = json.loads(line)
                p = event["payload"]
                if label == "first-register" and event["class"] == OP:
                    p["d0"] ^= 1
                elif (
                    event["class"] == FENCE
                    and label in ("opening-sha", "closing-sha")
                    and p["closing"] == (label == "closing-sha")
                ):
                    sha = p["save_sha256"]
                    p["save_sha256"] = ("1" if sha[0] == "0" else "0") + sha[1:]
                else:
                    continue
                lines[i] = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                assert len(lines[i]) == len(line)
                raw = b"".join(lines)
                path.write_bytes(raw)
                member["sha256"] = hashlib.sha256(raw).hexdigest()
                changed = True
                break
            if changed:
                break
        assert changed
        member_path.write_text(json.dumps(manifest, separators=(",", ":")))
        check = subprocess.run(
            [
                executables / "emucap",
                "verify-instruction-trace",
                target,
                "--manifest-sha256",
                file_digest(member_path),
            ],
            capture_output=True,
            text=True,
        )
        assert check.returncode and "save" in check.stderr.lower(), check.stderr


def session(args, out, cart, generated, reusable=None):
    out.mkdir()
    w = Witness(
        out,
        host_environment(
            args.binary,
            import_root=out.parent if reusable else None,
            EMUCAP_REPO_ROOT=str(ROOT),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_EMU_HOME=str(out / "home"),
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
                content_path=str(cart),
                start_frozen=True,
                sound=False,
                display=False,
                execution_profile="repeatable",
            ),
        )
        verify_launch(launch, args.binary)

        def save(path):
            w.call("save_state", dict(path=str(path)))
            return path

        def discover(path):
            w.call("load_state", dict(path=str(path)))
            assert w.call("get_state").get("restored_first_dispatch") is None
            w.call("step", dict(unit="frames", count=1))
            first = w.call("get_state")["restored_first_dispatch"]
            a = first["alignment"]
            assert first["ordinal"] == 0 and a["save_sha256"] == file_digest(path)
            assert (
                a["content_sha256"] == file_digest(cart)
                and a["content_md5"] == w.call("get_rom_info")["content_md5"]
            )
            return dict(
                path=str(path),
                bytes=path.stat().st_size,
                sha256=a["save_sha256"],
                alignment_frames=0,
                alignment=a,
            )

        def record(start, frames=1, reject=False):
            movie = out / f"neutral-{frames}.movie"
            movie.write_text("".join(f"{f}:\n" for f in range(frames)))
            status = w.call("status")
            origin = "external_save_alignment" if start else "next_frame_boundary"
            request = dict(
                frames=frames,
                origin=origin,
                input_path=str(movie),
                output_root=str(out),
                event_classes=[
                    "frame_boundary",
                    "frame_completed",
                    OP,
                    FENCE if start else "md_instruction_fence",
                ],
                require_repeatable=bool(start),
            )
            if start:
                request["save_start"] = start
            res, failed = w.call_result(
                "debug",
                dict(
                    operation="record_window",
                    arguments=request,
                    known_capability_revision=status["capability_revision"],
                ),
            )
            if reject:
                assert failed or res.get("integrity") != "complete", res
                return res
            assert not failed and res["integrity"] == "complete", res
            path = Path(res["bundle_path"])
            verify_bundle_host(path, launch)
            report = json.loads(
                subprocess.check_output(
                    [
                        args.bin / "emucap",
                        "verify-instruction-trace",
                        path,
                        "--manifest-sha256",
                        res["manifest_sha256"],
                    ]
                )
            )
            assert report["instruction_records"] > 0
            return path

        if reusable:
            declaration = reusable
        else:
            if not generated:
                w.call("step", dict(unit="frames", count=args.start_frame))
            original = save(out / "origin.mcs")
            if generated:
                w.call(
                    "write_memory", dict(memory_type="ram", address=0x2000, hex="ad")
                )
                alternate = save(out / "same-cpu-different-ram.mcs")
            declaration = discover(original)
            if generated:
                assert (
                    declaration["alignment"]["pc"] == 0x200
                    and declaration["alignment"]["opcode"] == 0x4E71
                ), declaration
                other = discover(alternate)
                assert {
                    k: v
                    for k, v in declaration["alignment"].items()
                    if k != "save_sha256"
                } == {k: v for k, v in other["alignment"].items() if k != "save_sha256"}
                assert declaration["sha256"] != other["sha256"]
                record(dict(declaration, path=str(alternate)), reject=True)
                record(
                    dict(
                        declaration,
                        sha256=other["sha256"],
                        bytes=other["bytes"],
                        path=str(alternate),
                    ),
                    reject=True,
                )
        split = [record(declaration), record(None)]
        whole = record(declaration, 2)
        s, j = trajectory(split), trajectory([whole])
        assert s["rows"] == j["rows"] and s["digest"] == j["digest"]
        closing, opening = s["fences"][1:3]
        for k in ("ordinal", "epoch", "tick"):
            assert closing[k] == opening[k]
        assert s["fences"][0]["epoch"] != j["fences"][0]["epoch"]
        assert s["first"]["pc"] == declaration["alignment"]["pc"]
        if generated and not reusable:
            reject_forged_anchor(args.bin, out, split[0])
            wrong = dict(
                declaration,
                alignment=dict(
                    declaration["alignment"],
                    opcode=declaration["alignment"]["opcode"] ^ 1,
                ),
            )
            rejected = record(wrong, reject=True)
            terminal = json.loads(
                (Path(rejected["bundle_path"]) / "manifest.json").read_text()
            )["terminal"]
            assert "first native 68000 dispatch" in terminal["reason"], terminal
            # Intervening writes, even to unused RAM, end the continuity claim.
            record(declaration)
            w.call("write_memory", dict(memory_type="ram", address=0x2000, hex="fe"))
            record(None, reject=True)
            w.call("step", dict(unit="instructions", count=5))
            partial = save(out / "instruction-park.mcs")
            # Issue the rejection from a fresh frame-owner park, isolating the saved file itself.
            w.call("step", dict(unit="frames", count=1))
            digest = file_digest(partial)
            wrong = dict(
                declaration,
                path=str(partial),
                sha256=digest,
                bytes=partial.stat().st_size,
                alignment=dict(declaration["alignment"], save_sha256=digest),
            )
            rejected = record(wrong, reject=True)
            assert "frame owner differs" in json.dumps(rejected), rejected
            # Recompute every file digest after transplanting a real frame marker
            # into a mid-frame save. The restored core clocks must independently reject it.
            raw = partial.read_bytes()
            prefix = int.from_bytes(raw[20:24], "little") & 0x7FFFFFFF
            assert raw[prefix : prefix + 8] == b"ECHSTATE"
            marked = (
                raw[:prefix]
                + b"ECHMDFRM"
                + raw[prefix + 8 : prefix + 72]
                + bytes.fromhex(declaration["alignment"]["content_sha256"])
                + raw[prefix + 72 : -32]
            )
            forged = out / "false-frame-marker.mcs"
            forged.write_bytes(marked + hashlib.sha256(marked).digest())
            digest = file_digest(forged)
            wrong = dict(
                declaration,
                path=str(forged),
                bytes=forged.stat().st_size,
                sha256=digest,
                alignment=dict(declaration["alignment"], save_sha256=digest),
            )
            failed = record(wrong, reject=True)
            assert (
                "rebased" in json.dumps(failed).lower()
                or "restore_unverified" in json.dumps(failed).lower()
            ), failed
        (out / "result.json").write_text(
            json.dumps(dict(declaration=declaration, split=s, joined=j), indent=2)
            + "\n"
        )
        return declaration, j["digest"]
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--content", type=Path)
    p.add_argument("--start-frame", default=5, type=int)
    args = p.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    cart = args.output / "reset.md"
    runpy.run_path(str(Path(__file__).with_name("md-processor-clock.py")))["fixture"](
        cart
    )
    for name, rom, generated in [("generated", cart, True)] + (
        [("retail", args.content.resolve(strict=True), False)] if args.content else []
    ):
        declaration, digest = session(args, args.output / name, rom, generated)
        _, independent = session(
            args, args.output / (name + "-independent"), rom, generated, declaration
        )
        assert digest == independent
