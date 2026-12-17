"""Compare native MD 68K/Z80 joint scheduling with independent CPU recordings."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import struct
import subprocess
import sys

from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port

VIEWS = {
    "joint": ("md_scheduler_instruction", "md_scheduler_instruction_fence"),
    "main": ("md_cpu_instruction", "md_instruction_fence"),
    "sound": ("md_z80_instruction", "md_z80_instruction_fence"),
}


def state_bytes(row, cpu):
    if cpu == 0:
        fields = [("sr", 2), ("usp", 4), ("ssp", 4)]
        fields.extend((prefix + str(i), 4) for prefix in ("d", "a") for i in range(8))
    else:
        fields = [(k, 2) for k in "af bc de hl af2 bc2 de2 hl2 ix iy sp".split()]
        fields.extend((k, 1) for k in "i r im iff1 iff2".split())
        fields.append(("bank", 4))
    return b"".join(int(row[k]).to_bytes(n, "little") for k, n in fields).hex()


def compact(value):
    return json.dumps(value, separators=(",", ":")).encode() + b"\n"


def session(args, folder, rom, warm, view, lengths, restore=False, extra_classes=()):
    folder.mkdir()
    bundles = folder / "bundles"
    bundles.mkdir()
    env = host_environment(args.binary, EMUCAP_EMU_HOME=str(folder / "home"),
                           EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(getattr(args,"repo",ROOT)))
    w = Witness(folder, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch", dict(system="md", content_path=str(rom), display=False,
                                       sound=False, start_frozen=True))
        verify_launch(launch, args.binary)
        status = w.call("status")
        op, fence = VIEWS[view]
        events = ["frame_boundary", op, fence, *extra_classes, "frame_completed"]
        assert set(events) <= {c["id"] for c in status["recording_capability"]["event_classes"]}
        if warm:
            w.call("step", dict(unit="frames", count=warm))
        save = folder / "start.state"
        if restore:
            w.call("save_state", dict(path=str(save)))
        summaries = []
        results = []
        digest = hashlib.sha256()
        lane_digests = [hashlib.sha256(), hashlib.sha256()]
        counts = [0, 0]
        ties = 0
        previous = None
        for index, length in enumerate(lengths):
            if restore and index:
                w.call("load_state", dict(path=str(save)))
            result = w.call("debug", dict(operation="record_window", known_capability_revision=status["capability_revision"],
                                           arguments=dict(frames=length, origin="next_frame_boundary", output_root=str(bundles),
                                                          event_classes=events, limits=dict(max_host_ms=30000))))
            root = Path(result["bundle_path"])
            verify_bundle_host(root, launch)
            receipt = json.loads(subprocess.check_output([args.bin / "emucap", "verify-instruction-trace", root,
                                                          "--manifest-sha256", result["manifest_sha256"]]))
            results.append({k: result[k] for k in ("bundle_path", "manifest_sha256")})
            fences = []
            relative = hashlib.sha256()
            for file in sorted((root / "events").glob("*.ndjson")):
                for line in file.open():
                    event = json.loads(line)
                    row, tick = event["payload"], event["clock"]["tick"]
                    if event["class"] == fence:
                        fences.append((tick, row))
                    if event["class"] != op:
                        continue
                    if view == "joint":
                        cpu = row["cpu_id"]
                        local, local_tick, state = row["local_ordinal"], row["cpu_tick"], row["state_le"]
                        if previous and previous[0] == tick:
                            ties += 1
                        previous = (tick, cpu)
                        key = "z80" if cpu else "m68k"
                        relative.update(compact([tick - fences[0][0], cpu, local - fences[0][1][key+"_ordinal"],
                                                 local_tick - fences[0][1][key+"_tick"], row["pc"], row["opcode"], state]))
                    else:
                        cpu = int(view == "sound")
                        local, local_tick, state = row["ordinal"], tick, state_bytes(row, cpu)
                    values = [local, local_tick, row["pc"], row["opcode"], state]
                    lane_digests[cpu].update(compact(values))
                    digest.update(compact([tick, cpu, *values]))
                    counts[cpu] += 1
            assert len(fences) == 2
            if view == "joint":
                last_tick, last = fences[-1]
                park = w.call("get_state")["scheduler_position"]
                assert park["valid"] and park["next_ordinal"] == last["ordinal"] and park["tick"] == last_tick
                assert all(park[k] == last[k] for k in ("epoch", "m68k_tick", "m68k_ordinal", "z80_tick", "z80_ordinal"))
                assert receipt["md_scheduler"]["end"]["z80"]["ordinal"] == last["z80_ordinal"]
            summaries.append(dict(fences=fences, relative=relative.hexdigest(), receipt=receipt["instruction_records"]))
        if view == "joint" and not restore:
            manifests = [json.loads((Path(r["bundle_path"]) / "manifest.json").read_text()) for r in results]
            scope = dict(origin="next_frame_boundary", f_start=manifests[0]["scope"]["f_start"], f_end=manifests[-1]["scope"]["f_end"])
            campaign = folder / "campaign.jsonl"
            campaign.write_bytes(b"".join(compact(v) for v in [scope, *results]))
            checked = json.loads(subprocess.check_output([args.bin / "emucap", "verify-instruction-campaign", campaign]))
            assert checked["instruction_records"] == sum(counts)
        if restore:
            assert summaries[0]["fences"][0][1]["epoch"] != summaries[1]["fences"][0][1]["epoch"]
            assert summaries[0]["relative"] == summaries[1]["relative"]
        summary = dict(counts=counts, ties=ties, digest=digest.hexdigest(), lanes=[h.hexdigest() for h in lane_digests],
                       windows=summaries, bundles=results, host_build=launch["host_build"])
        (folder / "result.json").write_text(json.dumps(summary, indent=2) + "\n")
        return summary
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


def batch_cartridge(path):
    # The setup program writes Z80 RAM through 68K bus requests. Run a short
    # continuous sound loop while long MULU instructions accumulate catch-up work.
    rom = bytearray(path.read_bytes())
    old = struct.pack(">HHI", 0x13fc, 0x76, 0xa00011)
    assert rom.count(old) == 1
    rom[rom.index(old):rom.index(old)+len(old)] = struct.pack(">HHI", 0x13fc, 0, 0xa00011)
    release = struct.pack(">HHI", 0x33fc, 0, 0xa11100) + bytes.fromhex("60fe")
    assert rom.count(release) == 1
    loop = rom.index(release) + 8
    # MOVEQ #-1,D0; MULU.W D0,D0; BRA back to MOVEQ.
    rom[loop:loop+6] = bytes.fromhex("70ff c0c0 60fa")
    struct.pack_into(">H", rom, 0x18e, sum(v[0] for v in struct.iter_unpack(">H", rom[0x200:])) & 65535)
    path.write_bytes(rom)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--real", type=Path)
    args = p.parse_args()
    args.output = args.output.resolve()
    args.output.mkdir()
    generated = args.output / "active.md"
    cartridge = runpy.run_path(str(Path(__file__).with_name("md-z80-recording.py")))["cartridge"]
    cartridge(generated, "active")
    cases = [("generated", generated, 0)]
    if args.real:
        cases.append(("real", args.real.resolve(strict=True), 120))
    for name, rom, warm in cases:
        run = lambda suffix, view, lengths, restore=False: session(args, args.output / (name + "-" + suffix), rom, warm, view, lengths, restore)
        whole = run("whole", "joint", [2])
        split = run("split", "joint", [1, 1])
        assert all(whole["counts"]) and split["digest"] == whole["digest"]
        for cpu, view in enumerate(("main", "sound")):
            solo = run(view, view, [2])
            assert solo["lanes"][cpu] == whole["lanes"][cpu]
    batch = args.output / "batch.md"
    cartridge(batch, "active")
    batch_cartridge(batch)
    batched = session(args, args.output / "batch", batch, 1, "joint", [1])
    assert batched["ties"] and all(batched["counts"]), batched
    session(args, args.output / "restore", generated, 3, "joint", [1, 1], True)
    held = args.output / "bus.md"
    cartridge(held, "bus")
    bus = session(args, args.output / "bus", held, 3, "joint", [1])
    assert bus["counts"][0] and not bus["counts"][1] and bus["windows"][0]["fences"][-1][1]["bus_requested"]


if __name__ == "__main__":
    main()
