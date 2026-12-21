"""Run a generated EE ELF that installs a guest IOP interrupt handler in IOP RAM."""

import argparse
import hashlib
from importlib import import_module
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from instruction_block import decoded_rows
from observation_speed import Witness, free_port
from pcsx2_elf_vblank_guest import ins

BLOCK = "ps2_iop_instruction_block"
FENCE = "ps2_iop_instruction_fence"
HANDLER = 0x801D0000
EE_RESULT = 0x300000
VECTOR = 0x80000080
JUMP = 0x08000000 | ((HANDLER >> 2) & 0x03FFFFFF)
RFE = 0x42000010
HANDLER_WORDS = [
    ins(15, 0, 26, 0x801D),  # k0 = private IOP result area base
    ins(35, 26, 27, 0x100),
    0,
    ins(9, 27, 27, 1),
    ins(43, 26, 27, 0x100),  # count guest interrupt admissions
    0x401B6800,
    0,  # mfc0 k1, Cause
    ins(43, 26, 27, 0x104),
    0x401B7000,
    0,  # mfc0 k1, EPC
    ins(43, 26, 27, 0x108),
    ins(15, 0, 26, 0x1F80),
    ins(35, 26, 27, 0x1070),
    0,  # read real I_STAT
    ins(43, 26, 0, 0x1070),  # acknowledge pending interrupts
    ins(15, 0, 26, 0x801D),
    ins(43, 26, 27, 0x10C),
    0x401A7000,
    0,  # mfc0 k0, EPC
    26 << 21 | 8,
    RFE,  # jr k0 ; RFE executes in taken delay slot
]


def fixture(path):
    words = [
        ins(15, 0, 10, 0x7000),
        0x408A6000,
        ins(15, 0, 8, 0xBC1D),
        ins(15, 0, 9, 0xBC00),
        ins(15, 0, 11, 0x30),
    ]

    def store(base, offset, word):
        words.extend(
            [
                ins(15, 0, 10, word >> 16),
                ins(13, 10, 10, word),
                ins(43, base, 10, offset),
            ]
        )

    for i, w in enumerate(HANDLER_WORDS):
        store(8, i * 4, w)
    for i in range(4):
        words.append(ins(43, 8, 0, 0x100 + 4 * i))
    store(9, 0x84, 0)
    store(9, 0x80, JUMP)
    words.extend([ins(35, 9, 10, 0x80), ins(43, 11, 10, 16)])
    loop = 0x100000 + 4 * len(words)
    for i in range(4):
        words.extend([ins(35, 8, 10, 0x100 + i * 4), ins(43, 11, 10, i * 4)])
    words.extend([0x08000000 | loop >> 2, 0])
    raw = bytearray(0x1000 + 4 * len(words))
    struct.pack_into(
        "<16sHHIIIIIHHHHHH",
        raw,
        0,
        b"\x7fELF\x01\x01\x01" + bytes(9),
        2,
        8,
        1,
        0x100000,
        52,
        0,
        0x20924001,
        52,
        32,
        1,
        0,
        0,
        0,
    )
    struct.pack_into(
        "<8I",
        raw,
        52,
        1,
        0x1000,
        0x100000,
        0x100000,
        4 * len(words),
        4 * len(words),
        7,
        16,
    )
    struct.pack_into(f"<{len(words)}I", raw, 0x1000, *words)
    path.write_bytes(raw)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "native", "output"):
        ap.add_argument("--" + k, type=Path, required=k != "native")
    args = ap.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    elf = out / "iop.elf"
    fixture(elf)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="iop-") as tmp:
        env = {
            **os.environ,
            "EMUCAP_PORT": str(free_port()),
            "EMUCAP_EMU_HOME": tmp,
            "EMUCAP_REPO_ROOT": str(args.repo),
            "EMUCAP_PCSX2_BIOS": str(args.bios),
        }
        if args.native:
            env.update(
                EMUCAP_PCSX2_BIN=str(args.native),
                EMUCAP_PCSX2_BRIDGE_BIN=str(args.bin / "emucap-pcsx2-bridge"),
            )
        w = Witness(out, env, binary=args.bin / "emucap-mcp")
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
            s = w.call("status")
            assert BLOCK in {
                c["id"] for c in s["recording_capability"]["event_classes"]
            }, s
            if s["state"] != "frozen":
                w.call("pause")
            w.speed({"mode": "unlimited"})

            def ram():
                reply = w.call(
                    "read_memory", dict(memory_type="ee", address=EE_RESULT, length=16)
                )
                return struct.unpack("<4I", bytes.fromhex(reply["hex"]))

            for _ in range(3):
                w.call("step", dict(unit="frames", count=30))
                if ram()[0]:
                    break
            baseline = ram()
            assert baseline[0] and baseline[2] and baseline[3], baseline
            installed = w.call(
                "read_memory", dict(memory_type="ee", address=EE_RESULT + 16, length=4)
            )
            assert int.from_bytes(bytes.fromhex(installed["hex"]), "little") == JUMP
            state_file = out / "guest.p2s"
            w.call("save_state", dict(path=str(state_file)))

            def capture(**limits):
                return import_module("pcsx2-ee-marked").debug(
                    w,
                    "record_window",
                    dict(
                        origin="next_frame_boundary",
                        frames=1,
                        event_classes=[
                            "frame_boundary",
                            BLOCK,
                            FENCE,
                            "frame_completed",
                        ],
                        output_root=str(out),
                        limits={"max_host_ms": 120000, **limits},
                    ),
                )

            def verify(item):
                return json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-instruction-trace",
                            item["bundle_path"],
                            "--manifest-sha256",
                            item["manifest_sha256"],
                        ]
                    )
                )

            def semantic_hash(item):
                # EIB1 encodes the initial absolute ordinal at bytes 8..16. All other
                # bytes, including absolute IOP tick, first state and every delta, remain.
                h = hashlib.sha256()
                for ev in import_module("pcsx2-ee-blocks").events(item, BLOCK):
                    raw = bytes.fromhex(ev["payload"]["block_hex"])
                    h.update(raw[:8] + raw[16:])
                return h.hexdigest()

            ref = capture()
            verified = verify(ref)
            terminal = ram()
            assert terminal[0] > baseline[0], (baseline, terminal)
            counts = dict(vector=0, handler=0, rfe=0, resume=0)
            next_pc = None
            for event in import_module("pcsx2-ee-blocks").events(ref, BLOCK):
                for _, _, state in decoded_rows(event, 133):
                    pc, word, slot = struct.unpack_from("<3I", state)
                    if next_pc is not None:
                        assert pc == next_pc, (pc, next_pc)
                        next_pc = None
                        counts["resume"] += 1
                    if pc == VECTOR and word == JUMP:
                        counts["vector"] += 1
                    if HANDLER <= pc < HANDLER + 4 * len(HANDLER_WORDS):
                        assert word == HANDLER_WORDS[(pc - HANDLER) // 4]
                        if pc == HANDLER:
                            counts["handler"] += 1
                        if word == RFE:
                            assert slot == 1
                            next_pc = struct.unpack_from("<I", state, 4 * (37 + 14))[0]
                            counts["rfe"] += 1
            assert all(counts.values()), counts
            assert (
                terminal[0] - baseline[0]
                == counts["handler"]
                == counts["rfe"]
                == counts["resume"]
            )
            assert terminal[1] & 0x7C == 0 and terminal[3] & 0x800
            assert (
                verified["event_class"] == BLOCK
                and verified["clock_domain"] == "pcsx2.iop_interpreter_cycle"
            ), verified
            assert verified["producer_coverage"]["status"] == "native_ordinals"
            assert verified["producer_coverage"]["cpu"] == "iop"
            continuation = capture()
            next_receipt = verify(continuation)
            assert (
                next_receipt["producer_coverage"]["first_ordinal"]
                == verified["producer_coverage"]["end_ordinal_exclusive"]
            )
            w.call("load_state", dict(path=str(state_file)))
            w.call("step", dict(unit="frames", count=1))
            restored = capture()
            restored_receipt = verify(restored)
            hashes = [semantic_hash(item) for item in (continuation, restored)]
            assert (
                restored_receipt["producer_coverage"]["clock_epoch"]
                > next_receipt["producer_coverage"]["clock_epoch"]
            )
            assert hashes[0] == hashes[1], hashes
            second = capture(max_events=4)
            assert second["integrity"] != "complete" and second["dropped"] > 0, second
            refused = subprocess.run(
                [
                    args.bin / "emucap",
                    "verify-instruction-trace",
                    second["bundle_path"],
                    "--manifest-sha256",
                    second["manifest_sha256"],
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            assert refused.returncode != 0, refused.stdout
            epochs = [
                next(import_module("pcsx2-ee-blocks").events(item, FENCE))["payload"][
                    "epoch"
                ]
                for item in [ref, second]
            ]
            assert epochs[1] > epochs[0], epochs
            (out / "result.json").write_text(
                json.dumps(
                    dict(
                        counts=counts,
                        epochs=epochs,
                        truncated_integrity=second["integrity"],
                        truncated_dropped=second["dropped"],
                        baseline=baseline,
                        terminal=terminal,
                        verified={k: v for k, v in verified.items() if k != "chunks"},
                        last_chain=verified["chunks"][-1]["chain_sha256"],
                        continuation={
                            k: next_receipt[k]
                            for k in (
                                "producer_coverage",
                                "f_start",
                                "f_end",
                                "instruction_records",
                            )
                        },
                        restored={
                            k: restored_receipt[k]
                            for k in (
                                "producer_coverage",
                                "f_start",
                                "f_end",
                                "instruction_records",
                            )
                        },
                        original_and_restored_state_and_tick=hashes,
                        manifest_sha256=ref["manifest_sha256"],
                    ),
                    indent=2,
                )
                + "\n"
            )
        finally:
            for log in Path(tmp).rglob("*.log"):
                if log.name in {"emuLog.txt", "pcsx2.log", "launch.log", "bridge.log"}:
                    (out / log.name).write_bytes(log.read_bytes()[-16384:])
            try:
                if session:
                    w.call("stop", {"launch_id": session["launch_id"]})
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
