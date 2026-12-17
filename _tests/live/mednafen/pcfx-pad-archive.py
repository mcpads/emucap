#!/usr/bin/env python3
"""Check port 0 transfer replay, inherited latch reads, and actual V810 guest RAM."""

import argparse
import importlib.util
import json
import struct
import tempfile
from pathlib import Path

from pcfx_pad_forgery import check as reject_rehashed
from state_sections import StateSections

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("saved", HERE / "pcfx-saved-v810.py")
saved = importlib.util.module_from_spec(spec)
spec.loader.exec_module(saved)
RAM = 0x13800
WORDS = [0x803, 0x542]
EVENT, FENCE = "pcfx_pad_transfer", "pcfx_pad_fence"


def prepare(checkpoint, path):
    saved.fixture.bitstring_state(checkpoint, path)
    state = StateSections(path.read_bytes())
    code = bytearray()

    def io(op, base, reg, displacement):
        code.extend(struct.pack("<HH", (op << 10) | reg << 5 | base, displacement))

    # Guest first consumes the previous state, twice issues a 1536-tick transfer,
    # then leaves a third publication pending while its maskable IRQs are disabled.
    io(0x39, 0, 4, 0x42)
    io(0x35, 5, 4, 0)
    io(0x39, 0, 4, 0x40)
    io(0x35, 5, 4, 2)
    for i in range(2):
        io(0x3D, 0, 0, 0)
        io(0x3D, 0, 1, 0)
        io(0x39, 0, 4, 0)
        io(0x2D, 4, 4, 8)
        code.extend(struct.pack("<H", 0x8400 | (-8 & 0x1FF)))  # BE to status polling.
        for j, addr in enumerate((0x42, 0x43, 0x40, 0x41)):
            io(0x38, 0, 4, addr)
            io(0x34, 5, 4, 4 + i * 4 + j)
    io(0x3D, 0, 0, 0)
    io(0x3D, 0, 1, 0)
    code.extend(bytes.fromhex("0068"))  # HALT
    order = "big" if state.big_endian else "little"
    regs = bytearray(128)
    regs[4:8] = (1).to_bytes(4, order)
    regs[20:24] = RAM.to_bytes(4, order)
    state.sections["V810"]["P_REG"] = bytes(regs)
    mem = bytearray(state.sections["MAIN"]["RAM"])
    entry = saved.fixture.ENTRY
    mem[entry : entry + len(code)] = code
    mem[RAM : RAM + 12] = bytes(12)
    state.sections["MAIN"]["RAM"] = bytes(mem)
    port = state.sections["INPUT"]
    port["latched"] = bytes((1, 0))
    port["data_latch"] = (0xF0003456).to_bytes(4, order) + bytes(4)
    port["control"] = bytes(len(port["control"]))
    port["LatchPending"] = bytes(len(port["LatchPending"]))
    path.write_bytes(state.encode())


def run(a, temp):
    if not a.cue:
        a.cue, a.member = saved.fixture.write_disc(temp, a.accurate)
    pending, src, final = (temp / name for name in ("pending", "source", "final"))

    def calibrate(w, path, output):
        saved.debug(
            w, "calibrate_saved_dispatch", dict(path=str(path), output_path=str(output))
        )

    with saved.launch(a, temp / "original") as (w, _):
        w.speed({"mode": "unlimited"})
        saved.warmup(w, w.call("status"), a.warmup)
        if not a.retail:
            checkpoint, controlled = temp / "checkpoint", temp / "controlled"
            w.call("save_state", dict(path=str(checkpoint)))
            prepare(checkpoint, controlled)
            w.call("load_state", dict(path=str(controlled)))
        w.call("save_state", dict(path=str(pending)))
        saved.first(w, "saved_next_v810_dispatch")
        calibrate(w, pending, src)
    with saved.launch(a, temp / "calibration") as (w, _):
        w.call("load_state", dict(path=str(src)))
        saved.first(w, "restored_first_dispatch")
        calibrate(w, src, final)
    declaration = saved.cli(a, "inspect-pcfx-save", final)

    def capture(w, folder, first, count, words=None, negative=False):
        opts = dict(
            origin="external_save_alignment" if first else "next_frame_boundary",
            frames=count,
            output_root=str(folder),
            limits=dict(max_host_ms=30000),
            event_classes=[
                "frame_boundary",
                "pcfx_cpu_instruction",
                "pcfx_v810_save_fence" if first else "pcfx_instruction_fence",
                EVENT,
                FENCE,
                "frame_completed",
            ],
        )
        if first:
            opts["save_start"] = declaration
        if words is not None:
            opts["poll_replay"] = dict(
                format="pcfx_pad0_transfer_replay_v1",
                entries=[dict(selector=0, controller_word=x) for x in words],
            )
        res, failed = w.call_result(
            "debug",
            dict(
                operation="record_window",
                arguments=opts,
                known_capability_revision=w.call("status")["capability_revision"],
            ),
        )
        if negative:
            assert failed or res["integrity"] != "complete", res
            return
        assert not failed and res["integrity"] == "complete" and res["dropped"] == 0, (
            res
        )
        ref = {k: res[k] for k in ("bundle_path", "manifest_sha256")}
        proof = saved.cli(
            a,
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        rows = []
        man = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_text())
        events = next(m["path"] for m in man["members"] if m["role"] == "events")
        with (Path(ref["bundle_path"]) / events).open() as file:
            for line in file:
                if EVENT in line:
                    row = json.loads(line)
                    rows.append(dict(tick=row["clock"]["tick"], **row["payload"]))
        return ref, proof, rows, man["scope"]

    indices = {}
    counts = []
    result = {}
    for name, parts in (("observed", [1, 1]), ("split", [1, 1]), ("whole", [2])):
        root = temp / name
        with saved.launch(a, root) as (w, _):
            refs, scopes, info = [], [], []
            for idx, n in enumerate(parts):
                words = (
                    None
                    if name == "observed"
                    else [
                        k
                        for chunk in counts[sum(parts[:idx]) : sum(parts[: idx + 1])]
                        for k in chunk
                    ]
                )
                ref, proof, rows, scope = capture(w, root, not idx, n, words)
                interval = proof["instruction_trace"]["pcfx_pad_transfers"]
                samples = [r for r in rows if r["kind"] == 0]
                reads = [r for r in rows if r["kind"] == 1]
                assert (
                    len(samples) == proof["polls"]
                    and len(reads)
                    == interval["closing"]["reads"] - interval["opening"]["reads"]
                )
                if name == "observed":
                    counts.append(
                        [(WORDS + [0x377])[j % 3] for j in range(len(samples))]
                    )
                if words is not None:
                    assert [r["supplied_word"] for r in samples] == words
                if not a.retail:
                    if not idx:
                        assert len(samples) == 3 and len(reads) == 10, rows
                        assert (
                            rows[0]["ready_before"]
                            and rows[0]["value"] == 0xF000
                            and rows[1]["value"] == 0x3456
                        )
                        applied = [r["applied_word"] for r in samples]
                        expected = bytes.fromhex("00f05634") + b"".join(
                            bytes((v >> 16 & 255, v >> 24 & 255, v & 255, v >> 8 & 255))
                            for v in applied[:2]
                        )
                        snapshot = root / "ram.mcs"
                        w.call("save_state", dict(path=str(snapshot)))
                        assert (
                            StateSections(snapshot.read_bytes()).sections["MAIN"][
                                "RAM"
                            ][RAM : RAM + 12]
                            == expected
                        )
                        assert (
                            samples[-1]["next_cpu_ordinal"]
                            == interval["closing"]["next_cpu_ordinal"]
                        )
                    else:
                        assert (
                            not rows
                            and proof["instruction_trace"]["instruction_records"] == 0
                        )
                info.append(
                    dict(
                        publications=len(samples),
                        reads=len(reads),
                        replayed=proof["replayed"],
                        instructions=proof["instruction_trace"]["instruction_records"],
                    )
                )
                if not a.retail and name == "split" and not idx:
                    result["rehashed_rejections"] = reject_rehashed(
                        a.bin / "emucap", Path(ref["bundle_path"]), root
                    )
                refs.append(ref)
                scopes.append(scope)
            index = root / "campaign.jsonl"
            header = dict(
                origin="external_save_alignment",
                f_start=scopes[0]["f_start"],
                f_end=scopes[-1]["f_end"],
            )
            index.write_text("".join(json.dumps(r) + "\n" for r in [header, *refs]))
            indices[name] = index
            result[name] = info
    result["comparison"] = saved.cli(
        a, "compare-instruction-campaigns", indices["split"], indices["whole"]
    )["dispatch_sha256"]
    if not a.retail:
        with saved.launch(a, temp / "limits") as (w, _):
            for words in ([], WORDS, WORDS + [0, 0], [0x1000]):
                capture(w, temp / "limits", True, 1, words, True)
        # Independent ordinary field. The restored controller has a transfer in flight;
        # external IRQs are masked and the V810 is already halted for this entire interval.
        st = StateSections(controlled.read_bytes())
        port = st.sections["INPUT"]
        order = "big" if st.big_endian else "little"
        latencies = bytearray(port["LatchPending"])
        latencies[:4] = (1536).to_bytes(4, order)
        port["LatchPending"] = bytes(latencies)
        ctrl = bytearray(port["control"])
        ctrl[0] = 1
        port["control"] = bytes(ctrl)
        st.sections["V810"]["Halted"] = (1).to_bytes(
            len(st.sections["V810"]["Halted"]), order
        )
        halted = temp / "halted-pending-transfer"
        halted.write_bytes(st.encode())
        with saved.launch(a, temp / "cpu-empty") as (w, _):
            w.call("load_state", dict(path=str(halted)))
            _, proof, rows, _ = capture(w, temp / "cpu-empty", False, 1, [0x411])
            assert proof["instruction_trace"]["instruction_records"] == 0
            assert (
                len(rows) == 1
                and rows[0]["next_cpu_ordinal"] == 0
                and rows[0]["applied_word"] & 0xFFF == 0x411
            ), rows
            result["cpu_empty_publication"] = rows[0]
        result["rejected_replay_lengths_or_bits"] = 4
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for key in ("output", "bin", "bios"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--cue", type=Path)
    parser.add_argument("--member", action="append", default=[])
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--accurate", action="store_true")
    a = parser.parse_args()
    a.mode = "ordinary"
    a.retail = bool(a.cue)
    with tempfile.TemporaryDirectory(prefix="pcfx-pad-") as t:
        result = run(a, Path(t))
    a.output.write_text(json.dumps(result, indent=2) + "\n")
