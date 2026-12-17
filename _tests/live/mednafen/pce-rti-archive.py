"""Qualify the eight-class HuCard IRQ/RTI archive against actual stack bytes and partitions."""

import argparse
import hashlib
import importlib
import json
from pathlib import Path
import shutil
import tempfile

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

irq = importlib.import_module("pce-irq-archive")
rti = importlib.import_module("pce-rti-returns")
guest = importlib.import_module("pce-accepted-irqs")
EVENT = "pce_rti_return"
FENCE = EVENT + "_fence"


def observations(path):
    rows, fences = [], []
    owner = None
    for segment in sorted((path / "events").glob("*.ndjson")):
        with segment.open() as stream:
            for line in stream:
                e = json.loads(line)
                p = e["payload"]
                if e["class"] == irq.CPU:
                    assert owner is None
                    if p["opcode"] == 0x40:
                        owner = (p, e["clock"]["tick"])
                elif e["class"] == EVENT:
                    cpu, tick = owner
                    assert (
                        p["cpu_ordinal"],
                        p["start_tick"],
                        p["pc"],
                        p["sp"],
                        p["p"],
                        p["stack_mpr"],
                        p["speed"],
                    ) == (
                        cpu["ordinal"],
                        tick,
                        cpu["pc"],
                        cpu["s"],
                        cpu["p"],
                        cpu["mpr1"],
                        cpu["speed"],
                    )
                    assert p["next_cpu_ordinal"] == p["cpu_ordinal"] + 1
                    assert (
                        e["clock"]["tick"]
                        == p["end_tick"]
                        == tick + (21 if p["speed"] else 84)
                    )
                    assert (
                        p["restored_p"] == p["popped_p"]
                        and p["restored_sp"] == (p["sp"] + 3) % 256
                    )
                    assert p["restored_pc"] == p["popped_lo"] | p["popped_hi"] << 8
                    owner = None
                    rows.append(p)
                elif e["class"] == FENCE:
                    fences.append(p)
    assert owner is None and [f["closing"] for f in fences] == [False, True]
    assert [e["index"] for e in rows] == list(
        range(fences[0]["completed"], fences[1]["completed"])
    )
    return rows, fences


def restored_cpu_hash(ref, base):
    digest = hashlib.sha256()
    for path in sorted((Path(ref["bundle_path"]) / "events").glob("*.ndjson")):
        with path.open() as events:
            for line in events:
                event = json.loads(line)
                if event["class"] != irq.CPU:
                    continue
                payload = event["payload"]
                del payload["epoch"]
                payload["ordinal"] -= base
                digest.update(
                    json.dumps(
                        [event["clock"]["tick"], payload],
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode()
                    + b"\n"
                )
    return digest.hexdigest()


def forge(cli, original, folder):
    reasons = {}
    for omitted in (False, True):
        with tempfile.TemporaryDirectory(dir=folder) as tmp:
            dest = Path(tmp) / original.name
            shutil.copytree(original, dest)
            manifest = dest / "manifest.json"
            m = json.loads(manifest.read_bytes())
            (member,) = [e for e in m["members"] if e["role"] == "events"]
            hit = False
            count = 0
            events = dest / member["path"]
            with (
                (original / member["path"]).open("rb") as src,
                events.open("wb") as out,
            ):
                for line in src:
                    e = json.loads(line)
                    if not hit and e["class"] == EVENT:
                        hit = True
                        if omitted:
                            continue
                        e["payload"]["cpu_ordinal"] += 1
                    e["sequence"] = count
                    out.write(json.dumps(e, separators=(",", ":")).encode() + b"\n")
                    count += 1
            assert hit
            m["counters"]["events"] = member["records"] = count
            m["counters"]["bytes"] = member["bytes"] = events.stat().st_size
            member["sha256"] = file_digest(events)
            manifest.write_text(json.dumps(m, separators=(",", ":")))
            reason = irq.public(
                cli,
                "verify-instruction-trace",
                dest,
                "--manifest-sha256",
                file_digest(manifest),
                failure=True,
            )
            assert "RTI" in reason, reason
            reasons["omitted" if omitted else "wrong_owner"] = reason
    return reasons


def session(args, folder, rom, handlers, synthetic, split, dense):
    folder.mkdir()
    cli = args.bin / "emucap"
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(irq.free_port()),
        EMUCAP_EMU_HOME=str(folder / "home"),
        EMUCAP_REPO_ROOT=str(irq.ROOT),
        EMUCAP_PCE_DIRECT_PAD="1",
    )
    w = irq.Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)

        def capture(origin, frames, budget=0, legacy=False):
            status = w.call("status")
            classes = irq.CLASSES if legacy else irq.CLASSES + [EVENT, FENCE]
            assert set(classes) <= {
                c["id"] for c in status["recording_capability"]["event_classes"]
            }
            req = dict(
                origin=origin,
                frames=frames,
                event_classes=classes,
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
            proof = irq.public(
                cli,
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                result["manifest_sha256"],
                failure=bool(budget),
            )
            if budget:
                return proof
            if legacy:
                assert (
                    proof["pce_irq"]["end_accepted"]
                    > proof["pce_irq"]["first_accepted"]
                )
                assert not proof["pce_irq"].get("returns")
                return dict(
                    manifest_sha256=result["manifest_sha256"], irq=proof["pce_irq"]
                )
            rows, fences = observations(path)
            services, _ = irq.inspect(path, rom)
            latest = rti.history(w)
            tail = [e for e in latest["events"] if e["index"] >= fences[0]["completed"]]
            assert tail and all(
                all(a[k] == v for k, v in b.items())
                for a, b in zip(rows[-len(tail) :], tail, strict=True)
            )
            span = proof["pce_irq"]["returns"]
            assert span["first_completed"] == fences[0]["completed"]
            assert (
                latest["completed"] == fences[1]["completed"] == span["end_completed"]
            )
            return (
                dict(bundle_path=str(path), manifest_sha256=result["manifest_sha256"]),
                rows,
                fences,
                services,
                proof,
            )

        first, rows, fences, services, proof = capture(
            "reset_release", 1 if split else 2
        )
        assert (
            rows[0]["pc"] == synthetic
            and rows[0]["restored_pc"] == 0xE000
            and rows[0]["popped_p"] == 0x15
        )
        nested = next(
            i
            for i, e in enumerate(rows)
            if e["pc"] == handlers[0xE180] and e["restored_pc"] == handlers[0xE140]
        )
        assert rows[nested + 1]["pc"] == handlers[0xE140]
        counts = list(guest.ram(w, 0, 3))
        assert (
            sum(counts) + 1 == len(rows)
            and counts[2] == counts[1] + 1
            and sum(counts[:2]) == len(services)
        )
        for h, address in ((0xE100, 0x40), (0xE140, 0x44), (0xE180, 0x48)):
            e = next(e for e in reversed(rows) if e["pc"] == handlers[h])
            assert guest.ram(w, address, 3) == bytes(
                [e["popped_p"], e["popped_lo"], e["popped_hi"]]
            )
        assert (len(rows) > 16) == dense
        refs = [first]
        summary = {
            "guest_counts": counts,
            "initial_rti": len(rows),
            "irq": len(services),
        }
        if split:
            save = folder / "origin.mcs"
            w.call("save_state", dict(path=str(save)))
            second, tail, tail_f, _, _ = capture("next_frame_boundary", 1)
            assert tail_f[0]["completed"] == fences[-1]["completed"]
            refs.append(second)
            w.call("load_state", dict(path=str(save)))
            assert rti.history(w)["completed"] == 0
            replay_ref, replay, load_f, _, _ = capture("next_frame_boundary", 1)

            def normalized(row, f):
                r = dict(row)
                del r["epoch"]
                r["index"] -= f["completed"]
                for k in ("cpu_ordinal", "next_cpu_ordinal"):
                    r[k] -= f["next_cpu_ordinal"]
                return r

            assert load_f[0]["epoch"] != tail_f[0]["epoch"]
            assert [normalized(e, load_f[0]) for e in replay] == [
                normalized(e, tail_f[0]) for e in tail
            ]
            original_cpu = restored_cpu_hash(second, tail_f[0]["next_cpu_ordinal"])
            assert (
                restored_cpu_hash(replay_ref, load_f[0]["next_cpu_ordinal"])
                == original_cpu
            )
            summary.update(
                save_sha256=file_digest(save),
                restored=len(tail),
                restored_cpu_sha256=original_cpu,
            )
            rows += tail
            if dense:
                summary["legacy_0060"] = capture("next_frame_boundary", 1, legacy=True)
                summary["loss"] = capture("next_frame_boundary", 1, 4)
                summary["forged"] = forge(cli, Path(first["bundle_path"]), folder)
        index = folder / "campaign.ndjson"
        index.write_text(
            "".join(
                json.dumps(x) + "\n"
                for x in [dict(origin="reset_release", f_start=0, f_end=2), *refs]
            )
        )
        summary["campaign"] = irq.public(cli, "verify-instruction-campaign", index)
        (folder / "result.json").write_text(json.dumps(summary, indent=2))
        return index, rows
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def terminal_irq_before_handler(args, folder):
    folder.mkdir()
    rom = folder / "edge.pce"
    rti.cartridge(rom, 0, True)
    w = irq.Witness(
        folder,
        host_environment(
            args.binary,
            EMUCAP_PORT=str(irq.free_port()),
            EMUCAP_EMU_HOME=str(folder / "home"),
            EMUCAP_REPO_ROOT=str(irq.ROOT),
        ),
        args.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)
        status = w.call("status")
        result = w.call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=status["capability_revision"],
                arguments=dict(
                    origin="reset_release",
                    frames=2,
                    output_root=str(folder),
                    event_classes=irq.CLASSES + [EVENT, FENCE],
                ),
            ),
        )
        path = Path(result["bundle_path"])
        verify_bundle_host(path, launch)
        m = json.loads((path / "manifest.json").read_bytes())
        assert (
            result["integrity"] == "unverifiable"
            and m["terminal"]["reason"]
            == "PCE IRQ handler has not reached its first actual opcode"
        )
        reason = irq.public(
            args.bin / "emucap",
            "verify-instruction-trace",
            path,
            "--manifest-sha256",
            result["manifest_sha256"],
            failure=True,
        )
        (folder / "result.json").write_text(
            json.dumps(
                dict(
                    reason=reason,
                    terminal=m["terminal"],
                    manifest_sha256=result["manifest_sha256"],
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
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output.mkdir(parents=True)
    for name, speed, dense in (("fast", 1, False), ("slow-dense", 0, True)):
        rom = args.output / (name + ".pce")
        synthetic, handlers = rti.cartridge(
            rom, speed, dense, reload=2 if dense else 31
        )
        split, a = session(
            args, args.output / (name + "-split"), rom, handlers, synthetic, True, dense
        )
        whole, b = session(
            args,
            args.output / (name + "-whole"),
            rom,
            handlers,
            synthetic,
            False,
            dense,
        )
        assert a == b
        comparison = irq.public(
            args.bin / "emucap", "compare-instruction-campaigns", split, whole
        )
        (args.output / (name + "-comparison.json")).write_text(
            json.dumps(comparison, indent=2)
        )
        print(name, len(a), comparison["dispatch_sha256"], flush=True)

    terminal_irq_before_handler(args, args.output / "irq-at-terminal")
