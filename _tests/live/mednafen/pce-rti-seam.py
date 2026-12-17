"""Put a completed RTI directly on a HuCard frame seam and falsify only its successor."""

import argparse
import importlib
import json
from pathlib import Path
import shutil

from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

irq = importlib.import_module("pce-irq-archive")
RTI = "pce_rti_return"
CLASSES = [*irq.CLASSES, RTI, RTI + "_fence"]


def cartridge(path):
    # Every stack byte is EA: repeated RTI restores PC=$EAEA and P=$EA as
    # SP walks the entire stack. Timer service pushes the same three values.
    rom = bytearray(32768)
    code = bytes.fromhex(
        "78 54 a9ff 5301 a9f8 5302 a903 8d0214 "
        "a900 8d000c a2ff 9a a200 a9ea 9d0021 e8 d0fa "
        "a901 8d010c 4ceaea"
    )
    rom[: len(code)] = code
    rom[0xAEA] = 0x40
    rom[0x100:0x104] = bytes.fromhex("9c0314 40")
    for v in (0x1FF6, 0x1FF8, 0x1FFA, 0x1FFC):
        rom[v : v + 2] = bytes.fromhex("00e1")
    rom[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(rom)


def session(args, rom, out, plan):
    out.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(irq.free_port()),
        EMUCAP_REPO_ROOT=str(irq.ROOT),
    )
    w = irq.Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", rom)
        verify_launch(launch, args.binary)
        refs = []
        reports = []
        actions = {"irq": 0, "dispatch": 0}
        trailing = None
        for i, frames in enumerate(plan):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin="reset_release" if not i else "next_frame_boundary",
                        frames=frames,
                        output_root=str(out),
                        event_classes=CLASSES,
                    ),
                ),
            )
            assert ref["integrity"] == "complete", ref
            path = Path(ref["bundle_path"])
            verify_bundle_host(path, launch)
            proof = irq.public(
                args.bin / "emucap",
                "verify-instruction-trace",
                path,
                "--manifest-sha256",
                ref["manifest_sha256"],
            )
            span = proof["pce_irq"]["returns"]
            reports.append(span)
            for line in (path / "events/segment-000.ndjson").open():
                ev = json.loads(line)
                cls = ev["class"]
                p = ev["payload"]
                if cls == RTI:
                    trailing = p
                elif trailing and cls in (irq.IRQ, irq.CPU):
                    is_irq = cls == irq.IRQ
                    assert p["pc"] == trailing["restored_pc"]
                    assert p["sp" if is_irq else "s"] == trailing["restored_sp"]
                    assert p["pushed_p" if is_irq else "p"] == trailing[
                        "restored_p"
                    ] & (0xEF if is_irq else 0xFF)
                    assert (
                        p["next_cpu_ordinal" if is_irq else "ordinal"]
                        == trailing["next_cpu_ordinal"]
                    )
                    actions["irq" if is_irq else "dispatch"] += 1
                    trailing = None
            assert bool(span["trailing_return"]) == bool(trailing)
            refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
        index = out / "campaign.ndjson"
        write_index(index, refs)
        return index, reports, refs, actions
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def write_index(index, refs):
    index.write_text(
        "".join(
            json.dumps(r) + "\n"
            for r in [dict(origin="reset_release", f_start=0, f_end=2), *refs]
        )
    )


def wrong_successor(cli, out, refs):
    src = Path(refs[1]["bundle_path"])
    dest = out / src.name
    shutil.copytree(src, dest)
    manifest = dest / "manifest.json"
    m = json.loads(manifest.read_bytes())
    (member,) = [v for v in m["members"] if v["role"] == "events"]
    data = dest / member["path"]
    owner = None
    changed = False
    with (src / member["path"]).open() as inp, data.open("wb") as sink:
        for line in inp:
            ev = json.loads(line)
            p = ev["payload"]
            # Change P on the leading $40 and its native completion coherently.
            # The second standalone window has no entry-P witness before that opcode.
            if owner is None and ev["class"] == irq.CPU:
                assert p["opcode"] == 0x40
                owner = p["ordinal"]
                p["p"] ^= 1
            elif not changed and ev["class"] == RTI and p["cpu_ordinal"] == owner:
                changed = True
                p["p"] ^= 1
            sink.write(json.dumps(ev, separators=(",", ":")).encode() + b"\n")
    assert changed
    member["sha256"] = file_digest(data)
    m["counters"]["bytes"] = member["bytes"] = data.stat().st_size
    manifest.write_text(json.dumps(m, separators=(",", ":")))
    h = file_digest(manifest)
    irq.public(cli, "verify-instruction-trace", dest, "--manifest-sha256", h)
    index = out / "altered.ndjson"
    write_index(index, [refs[0], dict(bundle_path=str(dest), manifest_sha256=h)])
    reason = irq.public(cli, "verify-instruction-campaign", index, failure=True)
    assert "PCE RTI continuation differs from restored CPU state" in reason, reason
    return reason


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    args = p.parse_args()
    args.bin = args.bin.resolve()
    out = args.output.resolve()
    out.mkdir(parents=True)
    rom = out / "stack.pce"
    cartridge(rom)
    split, a, refs, counts = session(args, rom, out / "split", [1, 1])
    whole, b, _, counts_b = session(args, rom, out / "whole", [2])
    assert counts == counts_b and counts["irq"] > 0 and counts["dispatch"] > 0
    tail = a[0]["trailing_return"]
    first = a[1]["first_action"]
    assert tail and not first["irq"] and first["position"] == tail, (tail, first)
    compare = irq.public(
        args.bin / "emucap", "compare-instruction-campaigns", split, whole
    )
    reason = wrong_successor(args.bin / "emucap", out, refs)
    result = dict(
        sha256=file_digest(rom),
        seam=tail,
        following=first,
        observed_continuations=counts,
        comparison=compare,
        resealed_rejection=reason,
    )
    (out / "result.json").write_text(json.dumps(result, indent=2))
