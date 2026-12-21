"""Qualify complete HuCard IRQ service records against the guest, history and independent launches."""

import argparse
import importlib
import json
import shutil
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

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

IRQ = "pce_accepted_irq"
FENCE = IRQ + "_fence"
CPU = "pce_cpu_instruction"
CLASSES = [
    "frame_boundary",
    CPU,
    "pce_instruction_fence",
    IRQ,
    FENCE,
    "frame_completed",
]


def public(cli, *args, failure=False):
    p = subprocess.run([cli, *args], text=True, capture_output=True)
    if failure:
        assert p.returncode != 0, args
        return p.stderr.strip()
    assert p.returncode == 0, p.stderr
    return json.loads(p.stdout)


def inspect(path, rom):
    raw = rom.read_bytes()
    irqs, fences = [], []
    owner = None
    with (path / "events/segment-000.ndjson").open() as stream:
        for line in stream:
            e = json.loads(line)
            p = e["payload"]
            if e["class"] == IRQ:
                assert owner is None
                assert (
                    p["end_tick"]
                    == e["clock"]["tick"]
                    == p["start_tick"] + (24 if p["speed"] else 96)
                )
                assert p["stack_mpr"] == 0xF8 and p["vector_mpr"] == 0
                assert p["vector"] in (0xFFF8, 0xFFFA)
                assert (
                    int.from_bytes(
                        raw[p["vector"] & 8191 : (p["vector"] & 8191) + 2], "little"
                    )
                    == p["handler_pc"]
                )
                assert p["handler_sp"] == (p["sp"] - 3) % 256
                owner = p
                irqs.append(p)
            elif e["class"] == CPU and owner is not None:
                assert (
                    p["ordinal"] == owner["next_cpu_ordinal"]
                    and p["epoch"] == owner["epoch"]
                )
                assert p["pc"] == owner["handler_pc"] and p["opcode"] == 0xBA
                assert p["s"] == owner["handler_sp"] and p["p"] == owner["handler_p"]
                assert e["clock"]["tick"] == owner["end_tick"]
                owner = None
            elif e["class"] == FENCE:
                fences.append(p)
    assert owner is None, "generated workload expects each handler inside this frame"
    assert len(fences) % 2 == 0 and fences
    for opening, closing in zip(fences[::2], fences[1::2]):
        assert not opening["closing"] and closing["closing"]
    assert [e["index"] for e in irqs] == list(
        range(fences[0]["accepted"], fences[-1]["accepted"])
    )
    return irqs, fences


def normalized(rows):
    return [
        {k: v for k, v in r.items() if k not in ("index", "epoch", "next_cpu_ordinal")}
        for r in rows
    ]


def reseal(cli, original, root):
    reasons = {}
    for change in ("wrong-owner", "omitted-service"):
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            dest = Path(tmp) / original.name
            m = json.loads((original / "manifest.json").read_bytes())
            (member,) = [e for e in m["members"] if e["role"] == "events"]
            path = dest / member["path"]
            shutil.copytree(original, dest)
            hit = False
            count = 0
            with (original / member["path"]).open("rb") as src, path.open("wb") as out:
                for line in src:
                    e = json.loads(line)
                    if not hit and e["class"] == IRQ:
                        hit = True
                        if change == "omitted-service":
                            continue
                        e["payload"]["next_cpu_ordinal"] += 1
                    e["sequence"] = count
                    out.write(json.dumps(e, separators=(",", ":")).encode() + b"\n")
                    count += 1
            assert hit
            m["counters"]["events"] = member["records"] = count
            m["counters"]["bytes"] = member["bytes"] = path.stat().st_size
            member["sha256"] = file_digest(path)
            manifest = dest / "manifest.json"
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            reason = public(
                cli,
                "verify-instruction-trace",
                dest,
                "--manifest-sha256",
                file_digest(manifest),
                failure=True,
            )
            expected = {
                "wrong-owner": "PCE IRQ service outside its next CPU dispatch",
                "omitted-service": "PCE IRQ service index differs from independent count",
            }
            assert expected[change] in reason, reason
            reasons[change] = reason
    return reasons


def session(args, folder, rom, dense, split):
    folder.mkdir()
    cli = args.bin / "emucap"
    guest = importlib.import_module("pce-accepted-irqs")
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PCE_DIRECT_PAD="1",
    )
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)

        def capture(origin, frames, budget=None):
            status = w.call("status")
            assert set(CLASSES) <= {
                c["id"] for c in status["recording_capability"]["event_classes"]
            }
            req = dict(
                frames=frames,
                origin=origin,
                event_classes=CLASSES,
                output_root=str(folder),
            )
            if budget:
                req["limits"] = dict(max_events=budget)
            result = w.call(
                "debug",
                dict(
                    operation="record_window",
                    arguments=req,
                    known_capability_revision=status["capability_revision"],
                ),
            )
            path = Path(result["bundle_path"])
            verify_bundle_host(path, launch)
            if budget:
                assert result["integrity"] != "complete", result
                return public(
                    cli,
                    "verify-instruction-trace",
                    path,
                    "--manifest-sha256",
                    result["manifest_sha256"],
                    failure=True,
                )
            proof = public(
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                result["manifest_sha256"],
            )
            rows, fences = inspect(path, rom)
            irq_proof = proof["pce_irq"]
            assert irq_proof == dict(
                first_accepted=fences[0]["accepted"],
                end_accepted=fences[-1]["accepted"],
                timer=sum(e["vector"] == 0xFFFA for e in rows),
                irq1=sum(e["vector"] == 0xFFF8 for e in rows),
                irq2=0,
            )
            history = guest.history(w)
            assert history["accepted"] == fences[-1]["accepted"]
            tail = history["events"]
            by = {e["index"]: e for e in rows}
            for e in tail:
                if e["index"] in by:
                    assert all(by[e["index"]][k] == v for k, v in e.items())
            return (
                dict(bundle_path=str(path), manifest_sha256=result["manifest_sha256"]),
                rows,
                proof,
                fences,
            )

        ref1, rows1, first, f1 = capture("reset_release", 1 if split else 2)
        initial = guest.ram(w, 0, 3)
        assert initial == bytes(
            (
                sum(r["vector"] == 0xFFFA for r in rows1),
                sum(r["vector"] == 0xFFF8 for r in rows1),
                1,  # software BRK was counted by the guest but absent from hardware services
            )
        ), (initial, len(rows1))
        assert guest.ram(w, 0x48, 1)[0] & 0x10
        if split:
            assert (len(rows1) > 16) == dense and len(rows1) > 0
            for vector, address in [(0xFFFA, 0x40), (0xFFF8, 0x44)]:
                last = next(e for e in reversed(rows1) if e["vector"] == vector)
                assert guest.ram(w, address, 3) == bytes(
                    (last["pushed_p"], last["pc"] & 255, last["pc"] >> 8)
                )
            save = folder / "origin.mcs"
            w.call("save_state", dict(path=str(save)))
            ref2, rows2, last, f2 = capture("next_frame_boundary", 1)
            assert (
                f1[-1]["accepted"] == f2[0]["accepted"]
                and f1[-1]["epoch"] == f2[0]["epoch"]
            )
            refs = [ref1, ref2]
            w.call("load_state", dict(path=str(save)))
            _, replay, _, loaded = capture("next_frame_boundary", 1)
            assert loaded[0]["epoch"] != f2[0]["epoch"]
            assert normalized(replay) == normalized(rows2)
            assert [
                e["next_cpu_ordinal"] - loaded[0]["next_cpu_ordinal"] for e in replay
            ] == [e["next_cpu_ordinal"] - f2[0]["next_cpu_ordinal"] for e in rows2]
            counts = [len(rows1), len(rows2)]
            rows = rows1 + rows2
        else:
            refs = [ref1]
            last = first
            rows = rows1
            counts = [len(rows)]
        scope = dict(
            origin="reset_release", f_start=first["f_start"], f_end=last["f_end"]
        )
        index = folder / "campaign.ndjson"
        index.write_text("".join(json.dumps(x) + "\n" for x in [scope, *refs]))
        campaign = public(cli, "verify-instruction-campaign", index)
        extras = {}
        if dense and split:
            extras["loss"] = capture("next_frame_boundary", 1, 4)
            extras["resealed"] = reseal(cli, Path(ref1["bundle_path"]), folder)
        (folder / "result.json").write_text(
            json.dumps(dict(counts=counts, archive=campaign, **extras), indent=2)
        )
        verified = folder / "campaign.json"
        verified.write_text(json.dumps(campaign, indent=2))
        return rows, index
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.bin = args.bin.resolve(strict=True)
    out = args.output.resolve()
    out.mkdir(parents=True)
    for name, reload, speed in [("normal", 31, 1), ("dense", 0, 0)]:
        rom = out / (name + ".pce")
        # Exercise both processor speeds; even at CSL the short-reload timer
        # must exceed the diagnostic 16-entry ring within a single frame.
        importlib.import_module("pce-accepted-irqs").cartridge(rom, reload, speed)
        a, split = session(args, out / (name + "-split"), rom, name == "dense", True)
        b, whole = session(args, out / (name + "-whole"), rom, name == "dense", False)
        assert a == b
        result = public(
            args.bin / "emucap",
            "compare-instruction-campaigns",
            split,
            whole,
        )
        (out / (name + "-comparison.json")).write_text(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
