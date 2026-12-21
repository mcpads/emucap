"""Compare independent cold Saturn SH-2 projections over actual VDP fields."""

from collections import deque
import argparse
import json
from pathlib import Path
import struct
import sys
import tempfile
from time import monotonic

from host_identity import file_digest, host_environment, verify_launch
import saturn_vdp_guest as guest
from state_sections import StateSections

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import campaign_stream
from observation_speed import Witness, free_port


def run(a):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        fw, cue, master_sleep, slave_sleep = guest.build(root, a.masked)
        rom = fw.read_bytes()
        reports = {}
        for lane, vector, sleep in (
            ("master", guest.MASTER_IRQ, master_sleep),
            ("slave", guest.SLAVE_IRQ, slave_sleep),
        ):
            op = "saturn_" + lane + "_instruction"
            fence = op + "_fence"
            arms = []
            with campaign_stream.compare(a.bin / "emucap") as verifier:
                for arm, width in enumerate(a.windows, 1):
                    own = root / (lane + str(arm))
                    own.mkdir()
                    env = host_environment(
                        a.binary,
                        EMUCAP_REPO_ROOT=str(a.repo),
                        EMUCAP_PORT=str(free_port()),
                        EMUCAP_EMU_HOME=str(own / "home"),
                        EMUCAP_MEDNAFEN_FIRMWARE=str(root),
                        EMUCAP_SATURN_JP_BIOS=str(fw),
                    )
                    w = Witness(own, env, a.bin / "emucap-mcp")
                    host = None
                    try:
                        w.process.initialize()
                        host = w.launch_frozen(
                            "saturn", cue, media_members=["field.bin", "field.sbi"]
                        )
                        verify_launch(host, a.binary)
                        assert w.call("status")["frame"] == 0
                        campaign_stream.begin(
                            verifier, "next_frame_boundary", 0, a.frames
                        )
                        first = None
                        waits = rtes = 0
                        start_time = monotonic()
                        services = []
                        return_path = deque()
                        vector_ticks = []
                        for i, start in enumerate(range(0, a.frames, width), 1):
                            end = min(a.frames, start + width)
                            st = w.call("status")
                            r = w.call(
                                "debug",
                                dict(
                                    operation="record_window",
                                    known_capability_revision=st["capability_revision"],
                                    arguments=dict(
                                        origin="next_frame_boundary",
                                        frames=end - start,
                                        event_classes=[
                                            "frame_boundary",
                                            op,
                                            fence,
                                            "frame_completed",
                                        ],
                                        output_root=str(own),
                                    ),
                                ),
                            )
                            assert r["integrity"] == "complete", r
                            stages = []
                            for f in sorted(
                                (Path(r["bundle_path"]) / "events").glob("*.ndjson")
                            ):
                                for line in f.open():
                                    e = json.loads(line)
                                    p = e["payload"]
                                    if e["class"] == fence:
                                        stages.append(p)
                                    if e["class"] != op:
                                        continue
                                    pc = p["pc"] & 0x1FFFFFFF
                                    assert (
                                        pc + 2 <= len(rom)
                                        and struct.unpack_from(">H", rom, pc)[0]
                                        == p["opcode"]
                                    )
                                    if first is None:
                                        first = [
                                            p["ordinal"],
                                            pc,
                                            p["opcode"],
                                            e["clock"]["tick"],
                                        ]
                                        assert first[:2] == [0, guest.ENTRY]
                                        assert (
                                            p["pc"]
                                            == struct.unpack_from(">I", rom, 0)[0]
                                        )
                                    if return_path:
                                        expected_pc, expected_delay = (
                                            return_path.popleft()
                                        )
                                        assert (pc, p["delay_slot"]) == (
                                            expected_pc,
                                            expected_delay,
                                        )
                                    if pc == vector:
                                        assert p["sr"] & 0xF0 == 0xF0
                                        services.append(e["frame"])
                                        vector_ticks.append(e["clock"]["tick"])
                                    if p["opcode"] == 0x002B:
                                        rtes += 1
                                        return_path.extend(
                                            [
                                                (pc + 2, True),
                                                (sleep + 2, False),
                                                (sleep + 4, True),
                                                (sleep, False),
                                            ]
                                        )
                                    if pc == sleep:
                                        waits += 1
                            assert len(stages) == 2
                            if lane == "slave":
                                if start == 0:
                                    assert (
                                        not stages[0]["enabled"]
                                        and stages[0]["enables"] == 0
                                    )
                                assert (
                                    stages[-1]["enabled"]
                                    and stages[-1]["enables"] == 1
                                    and stages[-1]["disables"] == 0
                                )
                            campaign_stream.release_window(
                                verifier, r, own, arm, i, end
                            )
                        v = w.call(
                            "read_memory",
                            dict(memory_type="workramh", address=0x1000, length=8),
                        )
                        counters = struct.unpack(">2I", bytes.fromhex(v["hex"]))
                        assert not return_path and w.call("status")["frame"] == a.frames
                        checkpoint = own / "completed.mcs"
                        w.call("save_state", dict(path=str(checkpoint)))
                        native = StateSections(checkpoint.read_bytes())
                        assert native.sections["BIOS_HASH"][
                            "sr_dig.data()"
                        ].hex() == file_digest(fw)
                        assert native.history[:8] == b"ECHSSFRM"
                        assert (
                            struct.unpack_from("<Q", native.history, 112)[0] == a.frames
                        )
                        checkpoint.unlink()
                        assert (
                            first is not None
                            and waits >= 1
                            and len(services) == rtes == counters[lane == "slave"]
                        ), (first, waits, len(services), rtes, counters)
                        if a.masked:
                            assert counters == (0, 0)
                        else:
                            assert services == list(range(a.frames)), (
                                a.frames,
                                services[:8],
                                services[-8:],
                            )
                            assert waits == a.frames + 1 and counters == (
                                a.frames,
                                a.frames,
                            ), (waits, counters)
                        arms.append(
                            dict(
                                first=first,
                                sleeps=waits,
                                service_fields=len(set(services)),
                                first_service_tick=vector_ticks[0]
                                if vector_ticks
                                else None,
                                last_service_tick=vector_ticks[-1]
                                if vector_ticks
                                else None,
                                rtes=rtes,
                                counters=counters,
                                elapsed_s=monotonic() - start_time,
                            )
                        )
                    finally:
                        try:
                            if host:
                                w.call("stop", dict(launch_id=host["launch_id"]))
                        finally:
                            w.process.close()
                result = campaign_stream.finish(verifier)
            reports[lane] = dict(arms=arms, comparison=result)
        assert (
            reports["master"]["arms"][0]["counters"]
            == reports["slave"]["arms"][0]["counters"]
        )
        return dict(
            firmware_sha256=file_digest(fw),
            track_sha256=file_digest(root / "field.bin"),
            lanes=reports,
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "repo", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--frames", type=int, default=8)
    p.add_argument("--windows", nargs=2, type=int, default=(2, 4))
    p.add_argument("--masked", action="store_true")
    args = p.parse_args()
    args.output.write_text(json.dumps(run(args), indent=2) + "\n")
