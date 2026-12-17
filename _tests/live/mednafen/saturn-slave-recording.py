"""Exercise applied SMPC power transitions, native slave dispatch and state restoration."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from host_identity import host_environment, verify_launch, verify_bundle_host
from state_sections import StateSections

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from observation_speed import ROOT, Witness, free_port

OP = "saturn_slave_instruction"
FENCE = OP + "_fence"


def prepare_state(src, dest, change):
    state = StateSections(src.read_bytes())
    order = "big" if state.big_endian else "little"

    def put(section, field, value):
        cells = state.sections[section]
        cells[field] = value.to_bytes(len(cells[field]), order, signed=value < 0)

    if change in ("enable", "disable"):
        # SMPC is between an accepted SSHON/SSHOFF command and the scheduler
        # applying it. Set only its pending command, never the CPU timestamp.
        put("SMPC", "SlaveSH2Pending", 1 if change == "enable" else -1)
    elif change == "sleep":
        put("SH2-S", "Pipe_ID", 0x7800001B)
        put("SH2-S", "EPending", 0)
        put("SH2-S", "SBYCR", 0)
        put("SH2-S", "Standby", 0)
        cpu = state.sections["SH2-S"]
        cpu["CtrlRegs"] = (0xF0).to_bytes(4, order) + cpu["CtrlRegs"][4:]
        put("EMUCAP-SSH2", "sleep_phase", 0)
    dest.write_bytes(state.encode())


def run(args, cue, members, out, synthetic, full_cache=False):
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_PORT=str(free_port()),
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_MEDNAFEN_FIRMWARE=str(args.bios.parent),
    )
    w = Witness(out, env, args.bin / "emucap-mcp")
    records = {}
    try:
        w.process.initialize()
        launch = w.launch_frozen("saturn", cue, media_members=members)
        try:
            verify_launch(launch, args.binary)
            w.call("step", dict(unit="frames", count=1))
            status = w.call("status")
            assert {
                OP,
                FENCE,
                "saturn_master_instruction",
                "saturn_master_instruction_fence",
            } <= {c["id"] for c in status["recording_capability"]["event_classes"]}

            def record(name):
                start = w.call("get_state")["slave_sh2_position"]
                result = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        known_capability_revision=status["capability_revision"],
                        arguments=dict(
                            origin="next_frame_boundary",
                            frames=1,
                            event_classes=[
                                "frame_boundary",
                                OP,
                                FENCE,
                                "frame_completed",
                            ],
                            output_root=str(bundles),
                            limits=dict(max_host_ms=30000),
                        ),
                    ),
                )
                bundle = Path(result["bundle_path"])
                verify_bundle_host(bundle, launch)
                proof = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-instruction-trace",
                            bundle,
                            "--manifest-sha256",
                            result["manifest_sha256"],
                        ]
                    )
                )
                end = w.call("get_state")["slave_sh2_position"]
                fences = []
                first = []
                digest = hashlib.sha256()
                delays = 0
                bios_words = 0
                bios = args.bios.read_bytes()
                with (bundle / "events/segment-000.ndjson").open() as stream:
                    for line in stream:
                        e = json.loads(line)
                        row = e["payload"]
                        if e["class"] == FENCE:
                            fences.append(e)
                        if e["class"] != OP:
                            continue
                        p = dict(row)
                        del p["epoch"]
                        p["ordinal"] -= start["next_ordinal"]
                        tick = e["clock"]["tick"] - start["tick"]
                        if len(first) < 20:
                            first.append([tick, p])
                        digest.update(
                            json.dumps(
                                [tick, p], separators=(",", ":"), sort_keys=True
                            ).encode()
                            + b"\n"
                        )
                        delays += row["delay_slot"]
                        pc = row["pc"] & 0x1FFFFFFF
                        if pc + 1 < len(bios) and name not in ("sleep", "sleep_idle"):
                            assert row["opcode"] == int.from_bytes(
                                bios[pc : pc + 2], "big"
                            ), row
                            bios_words += 1
                assert (
                    proof["instruction_records"]
                    == end["next_ordinal"] - start["next_ordinal"]
                )
                for fence, pos in zip(fences, (start, end), strict=True):
                    assert (
                        fence["clock"]["tick"] == pos["tick"]
                        and fence["clock"]["domain"] == pos["domain"]
                    )
                    assert fence["payload"]["ordinal"] == pos["next_ordinal"]
                    assert all(
                        fence["payload"][k] == pos[k]
                        for k in ("epoch", "enabled", "enables", "disables")
                    )
                r = records[name] = dict(
                    count=proof["instruction_records"],
                    start=start,
                    end=end,
                    first=first,
                    delay_slots=delays,
                    bios_words=bios_words,
                    digest=digest.hexdigest(),
                    manifest_sha256=result["manifest_sha256"],
                )
                return r

            def save(name):
                path = out / (name + ".state")
                w.call("save_state", dict(path=str(path)))
                return path

            def change(src, name):
                path = out / (name + ".state")
                prepare_state(src, path, name)
                w.call("load_state", dict(path=str(path)))

            if synthetic:
                baseline = save("disabled")
                assert (
                    bool(
                        StateSections(baseline.read_bytes()).sections["MAIN"][
                            "RecordedNeedEmuICache"
                        ][0]
                    )
                    == full_cache
                )
                off = record("off")
                assert (
                    not off["count"]
                    and not off["end"]["enabled"]
                    and off["start"]["tick"] == off["end"]["tick"]
                )
                change(baseline, "enable")
                active = record("enable")
                assert (
                    active["count"]
                    and active["bios_words"]
                    and active["delay_slots"]
                    and active["end"]["enabled"]
                )
                assert active["end"]["enables"] == active["start"]["enables"] + 1
                working = save("running")
                before = record("running")
                w.call("load_state", dict(path=str(working)))
                replay = record("restored")
                assert before["start"]["epoch"] != replay["start"]["epoch"]
                assert (
                    replay["digest"] == before["digest"]
                    and replay["count"] == before["count"]
                )
                change(working, "disable")
                r = record("disable")
                assert (
                    not r["end"]["enabled"]
                    and r["start"]["disables"] + 1 == r["end"]["disables"]
                )
                assert record("disabled_again")["count"] == 0
                if not full_cache:
                    change(working, "sleep")
                    assert record("sleep")["count"] == 1
                    assert record("sleep_idle")["count"] == 0
                    # Older saves predate reliable decode/fetch PC tracking.
                    legacy = StateSections(working.read_bytes())
                    del legacy.sections["EMUCAP-SSH2"]
                    for key in ("PC_ID", "PC_IF"):
                        legacy.sections["SH2-S"][key] = (0xDEADBEEE).to_bytes(
                            4, "big" if legacy.big_endian else "little"
                        )
                    path = out / "legacy.state"
                    path.write_bytes(legacy.encode())
                    w.call("load_state", dict(path=str(path)))
                    assert not w.call("get_state")["slave_sh2_position"]["valid"]
                    error, failed = w.call_result(
                        "debug",
                        dict(
                            operation="record_window",
                            known_capability_revision=status["capability_revision"],
                            arguments=dict(
                                origin="next_frame_boundary",
                                frames=1,
                                event_classes=["frame_boundary", OP, FENCE],
                                output_root=str(bundles),
                            ),
                        ),
                    )
                    assert (
                        failed
                        and "no verifiable frame origin" in error["error"]["message"]
                    ), error
                    w.call("step", dict(unit="frames", count=1))
                    recovered = record("legacy_refilled")
                    assert (
                        recovered["bios_words"]
                        and recovered["first"][0][1]["pc"] != 0xDEADBEEE
                    )

            else:
                for advance in (0, 60, 120, 300, 600):
                    if advance:
                        w.call("step", dict(unit="frames", count=advance))
                    checkpoint = save("game_before")
                    r = record("game_" + str(advance))
                    if r["count"]:
                        break
                assert r["count"], "No active slave dispatch in sampled game windows"
                before = StateSections(checkpoint.read_bytes())
                after = StateSections(save("game_after").read_bytes())
                matched = set()
                for _, row in r["first"]:
                    pc = row["pc"] & 0x1FFFFFFF
                    if not 0x06000000 <= pc < 0x08000000:
                        continue
                    off = pc & 0xFFFFF
                    for snapshot in (before, after):
                        word = snapshot.sections["MAIN"]["WorkRAMH"][off : off + 2]
                        assert (
                            int.from_bytes(
                                word, "big" if snapshot.big_endian else "little"
                            )
                            == row["opcode"]
                        )
                    matched.add(pc)
                r["wram_words_checked"] = len(matched)
                w.call("load_state", dict(path=str(checkpoint)))
                restored = record("game_restored")
                assert restored["start"]["epoch"] != r["start"]["epoch"]
                assert (
                    restored["digest"] == r["digest"]
                    and restored["count"] == r["count"]
                )
        finally:
            w.call("stop", dict(launch_id=launch["launch_id"]))
    finally:
        w.process.close()
    (out / "result.json").write_text(json.dumps(records, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--bios", type=Path, required=True)
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cue", type=Path)
    parser.add_argument("--member", action="append", default=[])
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    cue = args.output / "fixture.cue"
    (args.output / "fixture.bin").write_bytes(bytes(300 * 2048))
    cue.write_text(
        'FILE "fixture.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
    )
    run(args, cue, ["fixture.bin", "fixture.sbi"], args.output / "power", True)
    # The pinned core chooses full cache for this database product ID. Retain
    # the synthetic blank disc and verify the actual recorded core mode.
    cache_dir = args.output / "full-cache"
    cache_dir.mkdir()
    cache_cue = cache_dir / "fixture.cue"
    cache_cue.write_text(cue.read_text())
    image = bytearray(300 * 2048)
    image[0x20:0x27] = b"T-1507G"
    (cache_dir / "fixture.bin").write_bytes(image)
    run(
        args,
        cache_cue,
        ["fixture.bin", "fixture.sbi"],
        args.output / "cache-power",
        True,
        True,
    )
    if args.cue:
        run(args, args.cue, args.member, args.output / "game", False)
