"""Verify bounded SIF1 FIFO edges against independent IOP/EE instruction archives."""

import argparse
from collections import Counter
from importlib import import_module
import json, os, struct, subprocess, tempfile
from pathlib import Path
from observation_speed import Witness, free_port
from instruction_block import decoded_rows
from pcsx2_sif1_guest import fixture, EE_RESULT, EE_PACKET, IOP_BUFFER


def check_transfer(before, after):
    assert (
        before["epoch"] == after["epoch"]
        and after["first"] <= before["next"] < after["next"]
    )
    rows = [r for r in after["events"] if r["sequence"] >= before["next"]]
    assert [r["sequence"] for r in rows] == list(range(before["next"], after["next"]))
    roles = Counter(r["kind"] for r in rows)
    sources = {
        r["sequence"]: r
        for r in [*before["events"], *rows]
        if r["kind"] == "ee_payload_write"
    }
    data = []
    for r in rows:
        if r["kind"] in ("iop_payload_read", "iop_tag_read"):
            src = sources[r["source_sequence"]]
            assert (src["slot"], src["word"]) == (r["slot"], r["word"])
            assert r["sequence"] > src["sequence"]
            if r["kind"] == "iop_payload_read":
                assert 0 <= r["address"] - IOP_BUFFER < 16
                assert src["address"] - EE_PACKET - 16 == r["address"] - IOP_BUFFER
                data.append(r)
            else:
                assert r["address"] is None and 0 <= src["address"] - EE_PACKET < 16
    assert len(data) >= 4 and roles["iop_tag_read"] and roles["ee_payload_write"]
    return rows, roles


def check_cpu(ref, block, cpu, rows):
    need = {
        r[cpu]["ordinal"]: (r[cpu]["pc"], r[cpu]["opcode"], r[cpu]["tick"])
        for r in rows
        if r[cpu]
    }
    assert need
    actual = {}
    deliveries = {
        r["word"]: r["iop"]["ordinal"]
        for r in rows
        if r["kind"] == "iop_payload_read" and r["address"] == IOP_BUFFER
    }
    acknowledgments = {}
    stores = set()
    for event in import_module("pcsx2-ee-blocks").events(ref, block):
        p = event["payload"]
        start = p["ordinal"]
        end = start + p["rows"]
        if cpu == "ee" and not any(start <= n < end for n in need):
            continue
        for n, tick, state in decoded_rows(event, 133 if cpu == "iop" else 292):
            pc = struct.unpack_from("<I", state)[0]
            if cpu == "iop" and pc == 0x801D001C:
                opcode = struct.unpack_from("<I", state, 4)[0]
                k1 = struct.unpack_from("<I", state, (3 + 27) * 4)[0]
                if k1 in deliveries and n > deliveries[k1]:
                    assert (
                        opcode == 0xAF5B0104
                        and struct.unpack_from("<I", state, (3 + 26) * 4)[0]
                        == 0x801D0000
                    )
                    acknowledgments.setdefault(k1, n)
            if n in need:
                if cpu == "ee" and struct.unpack_from("<I", state, 8)[0] == 0xADAA0000:
                    t2 = struct.unpack_from("<Q", state, (3 + 2 * 10) * 8)[0]
                    t5 = struct.unpack_from("<Q", state, (3 + 2 * 13) * 8)[0]
                    assert t2 == 0x101 and t5 & 0xFFFFFFFF == 0xB000C400
                    stores.add(n)
                actual[n] = (
                    struct.unpack_from("<I", state)[0],
                    struct.unpack_from("<I", state, 4 if cpu == "iop" else 8)[0],
                    tick,
                )
    assert actual == need, (
        set(need) - set(actual),
        [(n, a, need[n]) for n, a in actual.items() if a != need[n]][:4],
    )
    if cpu == "iop":
        assert acknowledgments, deliveries
    else:
        assert stores
    return len(actual), len(acknowledgments) if cpu == "iop" else len(stores)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "native", "output"):
        ap.add_argument("--" + k, type=Path, required=k != "native")
    a = ap.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    elf = out / "sif.elf"
    fixture(elf)
    with tempfile.TemporaryDirectory(prefix="sf-", dir="/tmp") as home:
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_EMU_HOME=home,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_PCSX2_BIOS=str(a.bios),
        )
        if a.native:
            env.update(
                EMUCAP_PCSX2_BIN=str(a.native),
                EMUCAP_PCSX2_BRIDGE_BIN=str(a.bin / "emucap-pcsx2-bridge"),
            )
        w = Witness(out, env, binary=a.bin / "emucap-mcp")
        session = None
        try:
            w.process.initialize()
            session = w.call(
                "launch",
                dict(
                    system="ps2",
                    content_path=str(elf),
                    display=False,
                    sound=False,
                    execution_profile="pcsx2_iop_interpreter",
                ),
            )
            if w.call("status")["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})

            def ram():
                return struct.unpack(
                    "<5I",
                    bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(memory_type="ee", address=EE_RESULT, length=20),
                        )["hex"]
                    ),
                )

            def sif():
                return w.call("get_state")["sif1_dma"]

            for _ in range(10):
                w.call("step", dict(unit="frames", count=10))
                if ram()[1] >> 16 == 0x51F1:
                    break
            initial = ram()
            assert initial[1:3] == initial[3:] and initial[2] == 0x592E1681
            state = out / "sif.p2s"
            w.call("save_state", dict(path=str(state)))
            result = {}
            for cpu in ("iop", "ee"):
                before = sif()
                block = f"ps2_{cpu}_instruction_block"
                fence = f"ps2_{cpu}_instruction_fence"
                ref = import_module("pcsx2-ee-marked").debug(
                    w,
                    "record_window",
                    dict(
                        origin="next_frame_boundary",
                        frames=1,
                        event_classes=[
                            "frame_boundary",
                            block,
                            fence,
                            "frame_completed",
                        ],
                        output_root=str(out),
                        limits={"max_host_ms": 120000},
                    ),
                )
                proof = json.loads(
                    subprocess.check_output(
                        [
                            a.bin / "emucap",
                            "verify-instruction-trace",
                            ref["bundle_path"],
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                after = sif()
                rows, roles = check_transfer(before, after)
                count, guest = check_cpu(ref, block, cpu, rows)
                result[cpu] = dict(
                    edges=len(rows),
                    roles=roles,
                    matched_cpu_rows=count,
                    guest_dma_ack_stores=guest if cpu == "iop" else None,
                    guest_dma_start_stores=guest if cpu == "ee" else None,
                    frames=[proof["f_start"], proof["f_end"]],
                    epoch=after["epoch"],
                    index=[before["next"], after["next"]],
                    strict_cpu_records=proof["instruction_records"],
                    manifest=ref["manifest_sha256"],
                    example=next(r for r in rows if r["kind"] == "iop_payload_read"),
                    ram=ram(),
                )
            last = sif()
            w.call("step", dict(unit="frames", count=8))
            wrapped = sif()
            assert wrapped["first"] > last["next"] and len(wrapped["events"]) == 128
            w.call("load_state", dict(path=str(state)))
            restored = sif()
            assert restored["epoch"] > last["epoch"] and restored["next"] == 0
            result.update(
                server=w.call("status").get("server_build"),
                expired=[last["next"], wrapped["first"]],
                restore_epoch=[last["epoch"], restored["epoch"]],
                initial=initial,
            )
            (out / "proof.json").write_text(json.dumps(result, indent=2) + "\n")
        finally:
            try:
                if session:
                    w.call("stop", dict(launch_id=session["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
