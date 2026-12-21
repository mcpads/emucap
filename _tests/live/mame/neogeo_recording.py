#!/usr/bin/env python3
"""Compare two managed Neo Geo boot windows and validate opcode words against mounted firmware."""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import subprocess
import zipfile

from processor_clock import ROOT, Witness, free_port

OP = "neogeo_m68k_instruction"
FENCE = "neogeo_m68k_instruction_fence"
CLASSES = ["frame_boundary", FENCE, OP, "frame_completed"]
BIOS = {"neogeo_mvs": ("EMUCAP_NEOGEO_BIOS", "sp-s2.sp1"),
        "neogeo_aes": ("EMUCAP_NEOGEO_AES_BIOS", "neo-po.bin"),
        "neogeo_cd": ("EMUCAP_NEOGEO_CD_BIOS", "neocd.bin")}


def reference_regions(args):
    # MAME loads these specific official 16-bit images with ROM_GROUPWORD | ROM_REVERSE.
    with zipfile.ZipFile(args.bios) as archive:
        firmware = archive.read(BIOS[args.system][1])
    regions = [(0xc00000, firmware, "mainbios")]
    if args.system != "neogeo_cd" and args.content.stem.lower() == "neobombe":
        with zipfile.ZipFile(args.content) as archive:
            program = archive.read("093-p1.p1")
        # The vector page is switched separately from the fixed cartridge program.
        regions.append((0x80, program[0x80:], "cartridge_p1"))
    return regions


def verify_region_table(args, rom_info):
    table = rom_info["loaded_rom_regions"]
    canonical = json.dumps(table, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
    digest = hashlib.sha256(canonical).hexdigest()
    assert rom_info["loaded_rom_regions_sha256"] == digest
    regions = {r["tag"]: r for r in table["regions"]}
    assert table["system_bios"] == (2 if args.system == "neogeo_aes" else 1)
    if args.system == "neogeo_aes":
        assert {"name": args.content.stem, "device": ":cslot1", "list": "neogeo"} in table["software"]
    images = [(":mainbios", args.bios, BIOS[args.system][1])]
    if args.system != "neogeo_cd" and args.content.stem == "neobombe":
        images.append((":cslot1:maincpu", args.content, "093-p1.p1"))
    verified = {}
    for tag, archive, member in images:
        with zipfile.ZipFile(archive) as z:
            data = z.read(member)
        r = regions[tag]
        assert (r["byte_width"], r["byte_order"]) == (2, "big")
        # The archive's word order is little endian. On a big-endian host the native region
        # retains the loader's word swap. Little-endian MAME reverses each word again.
        if table["storage_byte_order"] == "big":
            swapped = bytearray(len(data))
            swapped[::2], swapped[1::2] = data[1::2], data[::2]
            data = bytes(swapped)
        expected_size = 524288 if args.system == "neogeo_mvs" and tag == ":mainbios" else len(data)
        assert r["size"] == expected_size
        padding = expected_size - len(data)
        assert hashlib.sha256(data + bytes(padding)).hexdigest() == r["sha256"], (tag, r)
        verified[tag] = dict(member=member, bytes=len(data), zero_padding=padding, sha256=r["sha256"])
    return dict(canonical_sha256=digest, storage_byte_order=table["storage_byte_order"], regions=verified,
                native_driver=table["driver"], native_selection=table["software"])


def inspect(cli, ref, regions):
    bundle = Path(ref["bundle_path"])
    receipt = json.loads(subprocess.check_output([cli, "verify-instruction-trace", bundle,
                                                  "--manifest-sha256", ref["manifest_sha256"]]))
    assert receipt["producer_coverage"]["status"] == "native_ordinals"
    manifest = json.loads((bundle/"manifest.json").read_text())
    assert manifest["terminal"]["final_execution_state"] == "frozen"
    assert manifest["cleanup"]["hooks"] == manifest["cleanup"]["sink"] == "released"
    digest = hashlib.sha256()
    fences, matched, count, prior = [], collections.Counter(), 0, None
    for member in sorted((bundle/"events").glob("*.ndjson")):
        for line in member.read_text().splitlines():
            event = json.loads(line)
            if event["class"] not in (OP, FENCE):
                continue
            payload, clock = event["payload"], event["clock"]
            assert clock["domain"] == "mame.device_execute"
            tick = clock["tick"]
            if event["class"] == FENCE:
                fences.append((payload["ordinal"], tick, payload["epoch"], payload["closing"]))
                continue
            assert fences and payload["epoch"] == fences[0][2] and payload["ordinal"] == fences[0][0] + count
            assert payload["a7"] == payload["ssp" if payload["sr"] & 0x2000 else "usp"]
            assert payload["pc"] % 2 == 0 and (prior is None or tick >= prior)
            prior = tick
            for base, data, name in regions:
                offset = payload["pc"]-base
                if 0 <= offset < len(data)-1:
                    expected = int.from_bytes(data[offset:offset+2], "little")
                    assert payload["opcode"] == expected, (name, hex(payload["pc"]), hex(expected), payload)
                    matched[name] += 1
                    break
            state = {k: v for k, v in payload.items() if k not in ("ordinal", "epoch")}
            digest.update(json.dumps([event["frame"], tick, state], sort_keys=True, separators=(",", ":")).encode()+b"\n")
            count += 1
    assert [f[3] for f in fences] == [False, True] and fences[0][2] == fences[1][2]
    assert fences[1][0]-fences[0][0] == count == receipt["instruction_records"]
    # Pinned Neo Geo raster is 384 × 264 at 6 MHz and main CPU runs at 12 MHz.
    screen_frames = receipt["f_end"] - receipt["f_start"]
    assert fences[1][1] - fences[0][1] == screen_frames * 384 * 264 * 2
    return dict(count=count, fences=fences, rom_words=dict(matched), sha256=digest.hexdigest())


def campaign(cli, out, name, runs):
    scope = [json.loads((Path(r["bundle_path"])/"manifest.json").read_text())["scope"] for r in runs]
    index = out/(name+".jsonl")
    rows = [dict(origin="next_frame_boundary", f_start=scope[0]["f_start"], f_end=scope[-1]["f_end"])]
    rows += [{k: r[k] for k in ("bundle_path", "manifest_sha256")} for r in runs]
    index.write_text("".join(json.dumps(r)+"\n" for r in rows))
    return json.loads(subprocess.check_output([cli, "verify-instruction-campaign", index]))


def execute(args, regions, directory, frames):
    directory.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(directory/"home"),
               EMUCAP_REPO_ROOT=str(ROOT))
    for key in ("EMUCAP_NEOGEO_MAME_BIN", "MAME_BIN", "EMUCAP_MAME_RAW_BIN"):
        env.pop(key, None)
    if args.binary:
        env["EMUCAP_NEOGEO_MAME_BIN"] = str(args.binary)
    env[BIOS[args.system][0]] = str(args.bios)
    if args.hash_dir:
        env["EMUCAP_NEOGEO_HASH_PATH"] = str(args.hash_dir)
    if args.bridge:
        env["EMUCAP_NEOGEO_BRIDGE_BIN"] = str(args.bridge)
    w = Witness(directory, env, args.mcp)
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        plan = w.call("launch_plan", {"system": args.system, "content_path": str(args.content)})
        if plan.get("next_action", {}).get("kind") == "review_input":
            plan = w.call("launch_plan", plan["next_action"]["then_call"]["arguments"])
        assert plan["ready_to_launch"], plan
        launch = w.call("launch", {**plan["preferred_launcher"]["args"], "display": False, "sound": False})
        status = w.call("status")
        assert status["contracts"]["state"] == "validated", status["contracts"]
        cap = status["recording_capability"]
        ids = {c["id"] for c in cap["event_classes"]}
        assert set(CLASSES) <= ids
        expected_origins = {"next_frame_boundary"}
        if "neogeo_m68k_save_fence" in ids:
            expected_origins.add("external_save_alignment")
        assert set(cap["origins"]) == expected_origins
        if status["state"] != "frozen":
            w.call("pause")
        table = verify_region_table(args, w.call("get_rom_info"))
        parked = w.call("status")["frame"]
        assert parked < args.start_frame-1, (parked, args.start_frame)
        limit = status["execution_limits"]["frame"]["max_count"]
        while parked < args.start_frame-1:
            count = min(args.start_frame-1-parked, limit)
            step = w.call("step", {"unit": "frames", "count": count})
            assert step["status"] == "completed"
            parked += count
            assert w.call("status")["frame"] == parked
        snapshot = directory/"origin.state"
        w.call("save_state", {"path": str(snapshot)})
        w.call("step", {"unit": "frames", "count": 1})
        output = directory/"bundles"
        output.mkdir()
        def record(n, reject=False, **options):
            options.setdefault("limits", {}).setdefault("max_host_ms", 30_000)
            return w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                          arguments=dict(frames=n, origin="next_frame_boundary", event_classes=CLASSES,
                                         output_root=str(output), **options)), error=reject)
        runs = [record(n) for n in frames]
        inspected = [inspect(args.cli, r, regions) for r in runs]
        for a, b in zip(inspected, inspected[1:]):
            assert a["fences"][1][:3] == b["fences"][0][:3]
        proof = campaign(args.cli, directory, "campaign", runs)
        assert proof["f_start"] == args.start_frame and proof["f_end"] == args.start_frame+sum(frames), proof
        assert proof["instruction_records"] == sum(item["count"] for item in inspected)
        assert sum(sum(item["rom_words"].values()) for item in inspected) > 0, inspected
        host = status["emulator_identity"]["host_build"]
        assert proof["runtime"]["emulator_build"] == host["binary_sha256"]
        assert proof["runtime"]["emulator_patchset_sha256"] == host["patchset_sha256"]
        assert host["loaded_rom_regions_sha256"] == table["canonical_sha256"]
        assert proof["runtime"]["loaded_rom_regions_sha256"] == table["canonical_sha256"]
        assert proof["runtime"]["firmware_manifest_sha256"] == hashlib.sha256(args.bios.read_bytes()).hexdigest()
        result = dict(campaign=proof, windows=inspected, hardware=args.system, launch=launch["launch_id"],
                      region_identity=table)
        if len(frames) > 1:
            w.call("load_state", {"path": str(snapshot)})
            assert w.call("status")["frame"] == args.start_frame-1
            # A restore starts a new observation epoch. Establish a fresh native screen fence.
            w.call("step", {"unit": "frames", "count": 1})
            replays = [record(n) for n in frames]
            repeated = [inspect(args.cli, ref, regions) for ref in replays]
            for a, b in zip(inspected, repeated):
                assert a["sha256"] == b["sha256"] and a["count"] == b["count"], (a, b)
                assert a["fences"][0][2] != b["fences"][0][2]
            result["restore"] = campaign(args.cli, directory, "restore", replays)
            filtered = record(1, reject=True, event_filters=[{"event_class": OP, "terms": [
                {"kind": "u64_range", "path": "pc", "start": 0xc00000, "length": 2}]}])
            assert "filter" in json.dumps(filtered).lower(), filtered
            partial = record(1, limits={"max_events": 4})
            manifest = json.loads((Path(partial["bundle_path"])/"manifest.json").read_text())
            assert manifest["terminal"]["integrity"] != "complete" and manifest["cleanup"]["hooks"] == "released"
            assert subprocess.run([args.cli,"verify-instruction-trace",partial["bundle_path"],
                                   "--manifest-sha256",partial["manifest_sha256"]],capture_output=True).returncode
            result["bounded_terminal"] = {"terminal":manifest["terminal"], "loss":manifest["loss"]}
        return result
    finally:
        try:
            if launch:
                assert w.call("stop", {"launch_id": launch["launch_id"]})["stopped"]
        finally:
            w.process.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", required=True, choices=BIOS)
    p.add_argument("--binary", type=Path)
    for name in ("bios", "content", "output"):
        p.add_argument("--"+name, type=Path, required=True)
    p.add_argument("--hash-dir", type=Path)
    p.add_argument("--bridge", type=Path)
    p.add_argument("--cli", type=Path, default=ROOT/"target/release/emucap")
    p.add_argument("--mcp", type=Path, default=ROOT/"target/release/emucap-mcp")
    p.add_argument("--start-frame", type=int, default=80)
    args = p.parse_args()
    for k,v in vars(args).items():
        if isinstance(v, Path): setattr(args,k,v.resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    regions = reference_regions(args)
    runs = []
    for i, frames in enumerate(([1,1], [2])):
        d = args.output/("launch-"+str(i+1))
        result = execute(args, regions, d, frames)
        (d/"result.json").write_text(json.dumps(result, indent=2)+"\n")
        runs.append(result)
    comparison = subprocess.run([args.cli,"compare-instruction-campaigns",args.output/"launch-1/campaign.jsonl",
                                 args.output/"launch-2/campaign.jsonl"],capture_output=True,text=True)
    summary = dict(system=args.system,runs=runs, comparison=json.loads(comparison.stdout) if comparison.returncode==0
                   else {"error":comparison.stderr.strip()}, firmware_archive_sha256=hashlib.sha256(args.bios.read_bytes()).hexdigest())
    (args.output/"result.json").write_text(json.dumps(summary,indent=2)+"\n")
    assert comparison.returncode==0, summary["comparison"]


if __name__ == "__main__":
    main()
