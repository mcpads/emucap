#!/usr/bin/env python3
"""Compare two cold MCPX campaigns using a PIT mode-2 IRQ, HLT and real-mode IRET."""

import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

import cold_forgery
from instruction_count import Witness, fixture, free_port

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import campaign_stream
from instruction_block import decoded_rows


def guest(root):
    template = root / "template"
    subprocess.run(
        ["qemu-img", "create", "-q", "-f", "qcow2", template, "8G"], check=True
    )
    fw, disc = fixture(root, template)
    (fw / "xemu_eeprom.bin").write_bytes(bytes(256))
    program = root / "pit.bin"
    subprocess.run(
        [
            "nasm",
            "-f",
            "bin",
            "-DPERIODIC_IRQ=1",
            Path(__file__).with_name("delayed_irq.asm"),
            "-o",
            program,
        ],
        check=True,
    )
    code = program.read_bytes()
    words = code + bytes(len(code) % 2)
    loader = b"".join(
        b"\xc7\x06" + struct.pack("<H", 0x700 + i) + words[i : i + 2]
        for i in range(0, len(words), 2)
    ) + bytes.fromhex("ea00070000")
    assert len(loader) <= 496
    mcpx = bytearray(512)
    mcpx[: len(loader)] = loader
    mcpx[496:499] = bytes.fromhex("e90dfe")
    (fw / "mcpx_1.0.bin").write_bytes(mcpx)
    return fw, disc, 0x700 + len(code) - 1


def rejected_cold(w, own):
    revision = w.call("status")["capability_revision"]
    late = w.call(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=revision,
            arguments=dict(
                origin="launch_first_instruction",
                frames=1,
                output_root=str(own),
                event_classes=[
                    "frame_boundary",
                    "xbox_x86_instruction_block",
                    "xbox_x86_launch_fence",
                    "frame_completed",
                ],
                limits=dict(max_host_ms=120000),
            ),
        ),
        error=True,
    )
    assert "untouched reset fence" in str(late), late


def run(a):
    with (
        tempfile.TemporaryDirectory(prefix="xbox-cold-") as tmp,
        campaign_stream.compare(a.bin / "emucap") as verifier,
    ):
        root = Path(tmp)
        fw, disc, iret_pc = guest(root)
        evidence = []
        for arm, width in enumerate(a.windows, 1):
            own = root / str(arm)
            own.mkdir()
            env = dict(
                os.environ,
                EMUCAP_PORT=str(free_port()),
                EMUCAP_EMU_HOME=str(own / "home"),
                EMUCAP_REPO_ROOT=str(a.repo),
                EMUCAP_XEMU_FIRMWARE=str(fw),
                EMUCAP_XEMU_QUALIFICATION_SHIFT="3",
            )
            if a.native:
                env["EMUCAP_XEMU_BIN"] = str(a.native)
            else:
                env.pop("EMUCAP_XEMU_BIN", None)
            w = Witness(own, env, a.bin / "emucap-mcp")
            host = None
            try:
                w.process.initialize()
                host = w.launch_frozen(
                    "xbox", disc, execution_profile="instruction_recording"
                )
                campaign_stream.begin(verifier, "launch_first_instruction", 0, a.frames)
                counts = dict(rows=0, halts=0, irets=0, handler_entries=0)
                first = None
                pending_return = False
                for index, start in enumerate(range(0, a.frames, width), 1):
                    end = min(start + width, a.frames)
                    status = w.call("status")
                    fence = "xbox_x86_" + (
                        "launch_fence" if start == 0 else "instruction_fence"
                    )
                    ref = w.call(
                        "debug",
                        dict(
                            operation="record_window",
                            known_capability_revision=status["capability_revision"],
                            arguments=dict(
                                origin="launch_first_instruction"
                                if start == 0
                                else "next_frame_boundary",
                                frames=end - start,
                                output_root=str(own),
                                event_classes=[
                                    "frame_boundary",
                                    "xbox_x86_instruction_block",
                                    fence,
                                    "frame_completed",
                                ],
                                limits=dict(max_host_ms=120000),
                            ),
                        ),
                    )
                    if arm == 1 and start == 0:
                        cold_forgery.verify(a.bin / "emucap", ref)
                    path = Path(ref["bundle_path"])
                    for chunk in sorted((path / "events").glob("*.ndjson")):
                        for line in chunk.open():
                            event = json.loads(line)
                            if event["class"] != "xbox_x86_instruction_block":
                                continue
                            for ordinal, tick, row in decoded_rows(event, 145):
                                pc = struct.unpack_from("<I", row)[0]
                                size = struct.unpack_from("<I", row, 24)[0]
                                op = bytes(row[28 : 28 + size])
                                if first is None:
                                    assert (ordinal, pc, op) == (
                                        0,
                                        0xFFFFFFF0,
                                        bytes.fromhex("e90dfe"),
                                    )
                                    first = dict(pc=pc, tick=tick, opcode_hex=op.hex())
                                if pending_return:
                                    assert op == b"\xeb\xfd", (pc, op)
                                    pending_return = False
                                if pc == iret_pc:
                                    assert op == b"\xcf"
                                    counts["irets"] += 1
                                    pending_return = True
                                if op == bytes.fromhex("ff060051"):
                                    entries, vector, kind = struct.unpack_from(
                                        "<QII", row, 139 * 4
                                    )
                                    assert (entries, vector, kind) == (
                                        counts["handler_entries"] + 1,
                                        0x30,
                                        3,
                                    )
                                    counts["handler_entries"] += 1
                                counts["halts"] += op == b"\xf4"
                                counts["rows"] += 1
                    campaign_stream.release_window(verifier, ref, own, arm, index, end)
                rejected_cold(w, own)
                ram = w.call(
                    "read_memory", dict(memory_type="cpu", address=0x5100, length=2)
                )
                serviced = int.from_bytes(bytes.fromhex(ram["hex"]), "little")
                assert (
                    serviced == counts["handler_entries"] == counts["irets"]
                    and serviced > 0
                )
                assert counts["halts"] >= serviced and first
                evidence.append(dict(first=first, ram_irq=serviced, **counts))
            finally:
                if host:
                    w.call("stop", dict(launch_id=host["launch_id"]))
                w.process.close()
        assert evidence[0] == evidence[1]
        comparison = campaign_stream.finish(verifier)
        own = root / "edited"
        own.mkdir()
        env.update(EMUCAP_EMU_HOME=str(own / "home"), EMUCAP_PORT=str(free_port()))
        w = Witness(own, env, a.bin / "emucap-mcp")
        host = None
        try:
            w.process.initialize()
            host = w.launch_frozen(
                "xbox", disc, execution_profile="instruction_recording"
            )
            w.call("write_memory", dict(memory_type="main", address=0x5200, hex="00"))
            assert w.call("status")["frame"] == 0
            rejected_cold(w, own)
        finally:
            if host:
                w.call("stop", dict(launch_id=host["launch_id"]))
            w.process.close()
        return dict(
            runs=evidence,
            comparison=comparison,
            reset_fence_refused_after_debug_write=True,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument("--windows", type=int, nargs=2, default=[12, 16])
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.write_text(json.dumps(run(args), indent=2) + "\n")
