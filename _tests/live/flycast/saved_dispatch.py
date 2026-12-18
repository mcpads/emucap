#!/usr/bin/env python3
"""Check the first actual SH-4 fetch after loading a generated title's VBlank save."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import struct

from dispatch_trace import ENTRY, FPSCR, WORDS, Witness, free_port, write_elf


def run(args, out, media, save, create, untraced=False):
    out.mkdir()
    env = dict(os.environ, EMUCAP_EMU_HOME=str(out / "home"),
               EMUCAP_PORT=str(free_port()), FLYCAST_APP=str(args.flycast))
    # The source and restore generations share only the witness output directory.
    env.setdefault("EMUCAP_EXPORT_ROOT", str(save.parent.absolute()))
    env.setdefault("EMUCAP_MEMORY_IMPORT_ROOT", str(save.parent.absolute()))
    w = Witness(out, env, args.mcp)
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch", dict(system="dc", content_path=str(media), sound=False, display=False))
        w.call("pause")
        cap = w.call("status")["capability_revision"]

        def debug(op, **params):
            return w.call("debug", dict(operation=op, arguments=params, known_capability_revision=cap))

        # Stop at a known loop instruction first, then advance a complete native VBlank.
        # This rules out taking a save in the middle of a CPU debugger callback.
        def loop_stop():
            return w.call("set_breakpoint", dict(kind="exec", start=ENTRY, end=ENTRY,
                                                  memory_type="cpu", pause_on_hit=True))["id"]

        def step(count):
            return w.call("step", dict(unit="frames", count=count))["status"]

        if args.content:
            if create:
                steps = args.frame - w.call("status")["frame"]
                assert steps > 0
                while steps:
                    batch = min(steps, 10)
                    assert step(batch) == "completed"
                    steps -= batch
            else:
                assert step(1) == "completed"
        else:
            point = loop_stop()
            assert step(10) == "interrupted"
            w.call("poll_events")
            w.call("clear_breakpoint", {"id": point})
            assert step(1) == "completed"
        if create:
            w.call("save_state", {"path": str(save)})
        if args.cross_park and not create:
            first_word = 0x0009 if args.sleep else 0x001B
            replacement = struct.pack("<3H", first_word, 0xAFFD, 0x0009)
            w.call("write_memory", dict(memory_type="ram", address=ENTRY & 0x00ffffff,
                                         hex=replacement.hex()))
            debug("set_trace", enabled=True)
            assert step(2) == "completed"
            tail = debug("get_trace", count=3)["trace"]
            assert any(r["opcode"] == first_word and r["pc"] == ENTRY for r in tail), tail
            debug("set_trace", enabled=False)
        params = {"path": str(save)}
        if args.verified:
            with save.open("rb") as stream:
                params["expected_sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
            before = w.call("get_state")
            frame = w.call("status")["frame"]
            mismatch = w.call("load_state", dict(params, expected_sha256="0" * 64), error=True)
            assert "state SHA-256 differs" in json.dumps(mismatch), mismatch
            after = w.call("get_state")
            assert before["state"] == after["state"] and w.call("status")["frame"] == frame
        loaded = w.call("load_state", params)
        if args.verified:
            assert loaded["sha256"] == params["expected_sha256"] and loaded["bytes"] == save.stat().st_size
        if args.verified:
            armed = w.call("get_state")["verified_restore_field"]
            assert armed["first_dispatch"] is None and armed["closing"] is None
            assert armed["sha256"] == params["expected_sha256"] and armed["bytes"] == save.stat().st_size

        if untraced:
            debug("set_trace", enabled=False)
            assert step(2) == "completed"
            field = w.call("get_state")["verified_restore_field"]
            assert field["closing"]["receiver_frame"] == armed["receiver_frame"] + 1
            (out / "field.json").write_text(json.dumps(field, indent=2) + "\n")
            # Change one guest byte after a second successful load. Its first-fetch
            # observation must disappear before the guest is allowed to run.
            w.call("load_state", params)
            w.call("write_memory", dict(memory_type="ram", address=0x80, hex="01"))
            assert "verified_restore_field" not in w.call("get_state")
            return None

        def verify_field(rows, point=None):
            if not args.verified:
                return
            first = rows[0]
            expected = {k:first[k] for k in ("ordinal", "pc", "opcode", "slot_kind", "fetch_sr", "registers")}
            expected["tick"] = first["clock"]["value"]
            if point is not None:
                rejected = w.call("load_state", params, error=True)
                assert "frozen interpreter VBlank" in json.dumps(rejected), rejected
                w.call("clear_breakpoint", {"id": point})
                assert step(1) == "completed"
            tail = debug("get_trace", count=1)
            debug("set_trace", enabled=False)
            field = w.call("get_state")["verified_restore_field"]
            assert field["sha256"] == armed["sha256"] and field["first_dispatch"] == expected
            assert field["receiver_frame"] + 1 == field["closing"]["receiver_frame"]
            assert field["opening_tick"] <= expected["tick"] <= field["closing"]["tick"]
            assert field["epoch"] == first["clock"]["clock_epoch"]
            count = field["closing"]["next_ordinal"]
            assert tail["trace"][-1]["ordinal"] + 1 == count
            assert tail["overwritten"] == max(0, count - tail["ring_capacity"])
            (out / "field.json").write_text(json.dumps(field, indent=2) + "\n")

        debug("set_trace", enabled=True)
        if args.content:
            before = w.call("get_state")["state"]
            pc = before["cpu.pc"]
            assert pc & 0x1f000000 == 0x0c000000, hex(pc)
            memory = w.call("read_memory", dict(memory_type="ram", address=pc & 0xffffff, length=2))
            assert step(1) == "completed"
            field = w.call("get_state")["verified_restore_field"]
            row = field["first_dispatch"]
            assert row["pc"] == pc and row["opcode"] == int.from_bytes(bytes.fromhex(memory["hex"]), "little")
            assert row["ordinal"] == 0 and row["slot_kind"] == 0
            for key, value in row["registers"].items():
                if isinstance(value, list):
                    assert value == [before[f"cpu.{key}{i}"] for i in range(len(value))]
                else:
                    assert value == before["cpu." + key]
            tail = debug("get_trace", count=32)
            expected_loss = max(0, field["closing"]["next_ordinal"] - tail["ring_capacity"])
            assert tail["overwritten"] == expected_loss
            assert tail["trace"][-1]["ordinal"]+1 == field["closing"]["next_ordinal"]
            assert field["receiver_frame"]+1 == field["closing"]["receiver_frame"]
            (out / "field.json").write_text(json.dumps(field, indent=2) + "\n")
            return [dict(row, clock={"value":row["tick"],"clock_epoch":field["epoch"]})]
        if args.sleep:
            assert step(1) == "completed"
            trace = debug("get_trace", count=4096)
            rows = trace["trace"]
            assert rows and trace["overwritten"] == 0, trace
            assert [r["ordinal"] for r in rows] == list(range(len(rows)))
            words = (0x001B, 0xAFFD, 0x0009)
            for row in rows:
                index = (row["pc"] - ENTRY) // 2
                assert 0 <= index < len(words) and row["pc"] == ENTRY + 2 * index
                assert row["opcode"] == words[index] and row["slot_kind"] == int(index == 2)
            verify_field(rows)
            return rows
        point = loop_stop()
        assert step(1) == "interrupted"
        w.call("poll_events")
        assert step(1) == "interrupted"
        w.call("poll_events")
        trace = debug("get_trace", count=32)
        rows = trace["trace"]
        assert 12 <= len(rows) <= 24 and trace["overwritten"] == 0, trace
        assert [row["ordinal"] for row in rows] == list(range(len(rows))), rows
        assert rows[0]["slot_kind"] == 0
        for row in rows:
            i = (row["pc"] - ENTRY) // 2
            assert 0 <= i < 12 and row["pc"] == ENTRY + 2 * i and row["opcode"] == WORDS[i]
            assert row["slot_kind"] == {7: 2, 11: 1}.get(i, 0)
            if i == 7:
                assert row["fetch_sr"] & 1 == 0 and row["registers"]["sr"] & 1
            assert [len(row["registers"][k]) for k in ("r", "r_bank", "fr", "xf")] == [16, 8, 16, 16]
        assert {row["slot_kind"] for row in rows} == {0, 1, 2}
        verify_field(rows, point)
        return rows
    finally:
        try:
            if launch:
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("output", "flycast", "mcp"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--content", type=Path, help="use a privately supplied title with --verified")
    parser.add_argument("--frame", type=int, default=400)
    parser.add_argument("--cross-park", action="store_true",
                        help="switch the disposable destination to the opposite SLEEP/busy loop before restore")
    parser.add_argument("--verified", action="store_true", help="require native digest-bound loading")
    parser.add_argument("--sleep", action="store_true",
                        help="capture a complete low-occupancy field from a SLEEP loop")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    media, save = out / "delay.elf", out / "vblank.state"
    if args.content:
        if not args.verified or args.sleep or args.cross_park:
            parser.error("--content requires --verified and a title-owned workload")
        media = args.content.resolve(strict=True)
    else:
        write_elf(media, struct.pack("<3H", 0x001B, 0xAFFD, 0x0009) if args.sleep else
                  struct.pack("<14H2I", *WORDS, ENTRY + 16, FPSCR))
    first = run(args, out / "origin", media, save, True)
    repeated = run(args, out / "independent", media, save, False)

    def guest(rows):
        return [dict(ordinal=r["ordinal"], pc=r["pc"], opcode=r["opcode"], slot_kind=r["slot_kind"],
                     fetch_sr=r["fetch_sr"], registers=r["registers"], tick=r["clock"]["value"]) for r in rows]

    if guest(first) != guest(repeated):
        (out / "difference.json").write_text(json.dumps({"origin":guest(first), "other":guest(repeated)}, indent=2))
        raise AssertionError("the restored guest prefix diverged; see difference.json")
    if args.verified:
        left, right = [json.loads((out / label / "field.json").read_text()) for label in ("origin", "independent")]
        assert left["closing"]["next_ordinal"] == right["closing"]["next_ordinal"]
        assert left["closing"]["tick"] == right["closing"]["tick"]
        if not args.content:
            run(args, out / "untraced", media, save, False, untraced=True)
            untraced = json.loads((out / "untraced/field.json").read_text())
            assert left["first_dispatch"] == untraced["first_dispatch"]
            for key in ("next_ordinal", "tick"):
                assert left["closing"][key] == untraced["closing"][key]
    with media.open("rb") as stream:
        media_digest = hashlib.file_digest(stream, "sha256").hexdigest()
    result = {"save_sha256": hashlib.sha256(save.read_bytes()).hexdigest(),
              "media_sha256": media_digest,
              "native_sha256": hashlib.sha256(args.flycast.read_bytes()).hexdigest(),
              "dispatches": len(first), "first": first[0], "independent_first": repeated[0]}
    (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
