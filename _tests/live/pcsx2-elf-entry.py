"""Verify the first direct ELF fetch and guest VBlank handling on the EE interpreter."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from importlib import import_module
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import time

from observation_speed import Witness, free_port
import pcsx2_elf_vblank_guest as guest

archive = import_module("pcsx2-ee-marked")
blocks = import_module("pcsx2-ee-blocks")
FENCE = "ps2_ee_elf_entry_fence"


def reset_vector(a, elf):
    with archive.launch(a, a.output / "reset-vector", elf) as w:
        reset = w.call("reset")
        pc = w.call("get_state")["state"]["cpu.pc"]
        assert pc == reset["post_reset_pc"] == 0xBFC00000
        instructions = w.call("disassemble", {"address": pc, "count": 2})[
            "instructions"
        ]
        with a.bios.open("rb") as firmware:
            assert (
                "".join(row["bytes"] for row in instructions) == firmware.read(8).hex()
            )
        origins = w.call("status")["recording_capability"]["origins"]
        assert (
            "reset_release" not in origins and "launch_first_instruction" not in origins
        )
        target = pc + 4
        bp = w.call(
            "set_breakpoint",
            dict(
                kind="exec",
                memory_type="ee",
                start=target,
                end=target,
                pause_on_hit=True,
            ),
        )
        w.call("resume")
        deadline = time.monotonic() + 20
        while w.call("status")["state"] != "frozen":
            assert time.monotonic() < deadline, (
                "first sequential BIOS breakpoint missed"
            )
            time.sleep(0.05)
        event = w.call("poll_events")
        assert event["dropped"] == 0 and any(
            row["breakpoint_id"] == bp["id"] and row["pc"] == target
            for row in event["events"]
        )
        observed = w.call("get_state")["processor_observation"]
        assert observed["pc"] == target and observed["clock"]["valid"]
        return dict(
            reset=reset,
            instructions=instructions,
            first_sequential=observed,
            origins=origins,
        )


def record(a, elf, width, mutation=None):
    out = a.output / (mutation or f"width-{width}")
    out.mkdir()
    bios = getattr(a, "bios_reset", False)
    first_origin = "reset_release" if bios else "launch_first_instruction"
    entry_frame = None
    refs = []
    counts = dict(entry=0, handler=0, eret=0, foreground=0)
    with tempfile.TemporaryDirectory(prefix="ee-entry-", dir="/tmp") as home:
        env = dict(
            os.environ,
            EMUCAP_EMU_HOME=home,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PORT=str(free_port()),
            EMUCAP_PCSX2_BIOS=str(a.bios),
        )
        if a.native:
            env.update(
                EMUCAP_PCSX2_BIN=str(a.native),
                EMUCAP_PCSX2_BRIDGE_BIN=str(a.bin / "emucap-pcsx2-bridge"),
            )
        w = Witness(out, env, binary=a.bin / "emucap-mcp")
        launch = None
        try:
            w.process.initialize()
            launch = w.call(
                "launch",
                dict(
                    system="ps2",
                    display=False,
                    sound=False,
                    content_path=str(elf),
                    start_frozen=True,
                    execution_profile="pcsx2_bios_reset" if bios else "pcsx2_elf_entry",
                ),
            )
            s = w.call("status")
            edge = s["launch_start"]
            assert (
                edge["pc"] == (0xBFC00000 if bios else guest.ENTRY)
                and s["state"] == "frozen"
            ), s
            absolute_frame = edge["frame"]
            if bios:
                assert (absolute_frame, edge["ordinal"], edge["tick"]) == (0, 0, 0)
            else:
                assert edge["ordinal"] > 0 and edge["tick"] > 0
            elapsed = 0
            while elapsed < a.frames:
                n = min(
                    (1 if bios and entry_frame is None else width), a.frames - elapsed
                )
                op = "next_frame_boundary" if elapsed else first_origin
                desc = dict(
                    origin=op,
                    frames=n,
                    event_classes=[
                        "frame_boundary",
                        archive.BLOCK,
                        archive.FENCE
                        if elapsed
                        else ("ps2_ee_bios_reset_fence" if bios else FENCE),
                        "frame_completed",
                    ],
                    output_root=str(out),
                    limits={"max_host_ms": 120000},
                )
                if mutation:
                    if mutation == "consumed":
                        accepted = archive.debug(w, "record_window", desc)
                        assert accepted["integrity"] == "complete"
                    else:
                        old = w.call(
                            "read_memory",
                            dict(memory_type="ee", address=0x300000, length=1),
                        )
                        w.call(
                            "write_memory",
                            dict(memory_type="ee", address=0x300000, hex=old["hex"]),
                        )
                    result, failed = w.call_result(
                        "debug",
                        dict(
                            operation="record_window",
                            arguments=desc,
                            known_capability_revision=w.call("status")[
                                "capability_revision"
                            ],
                        ),
                    )
                    if failed:
                        assert "entry" in str(result).lower(), result
                    else:
                        assert result["integrity"] != "complete", result
                        checked = subprocess.run(
                            [
                                a.bin / "emucap",
                                "verify-instruction-trace",
                                result["bundle_path"],
                                "--manifest-sha256",
                                result["manifest_sha256"],
                            ],
                            capture_output=True,
                            text=True,
                        )
                        assert (
                            checked.returncode
                            and result["cleanup"]["hooks"] == "released"
                        )
                    if mutation == "same-byte-write":
                        # A revoked partial-field loader edge cannot be promoted to an ordinary VSync.
                        regular = archive.capture(w, out, 1)
                        checked = json.loads(
                            subprocess.check_output(
                                [
                                    a.bin / "emucap",
                                    "verify-instruction-trace",
                                    regular["bundle_path"],
                                    "--manifest-sha256",
                                    regular["manifest_sha256"],
                                ]
                            )
                        )
                        assert (
                            checked["f_start"] == edge["frame"] + 1
                            and checked["f_end"] == edge["frame"] + 2
                        ), checked
                    return dict(
                        rejected=True,
                        error=result.get("error"),
                        integrity=result.get("integrity"),
                    )
                ref = archive.debug(w, "record_window", desc)
                assert ref["integrity"] == "complete" and not ref["dropped"], ref
                refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
                if bios and not elapsed:
                    ordinal, tick, state = next(blocks.full_rows(ref))
                    pc, opcode, delay = struct.unpack_from("<3Q", state)
                    status = struct.unpack_from("<Q", state, (72 + 12) * 8)[0]
                    with a.bios.open("rb") as f:
                        assert opcode == struct.unpack("<I", f.read(4))[0]
                    assert (ordinal, tick, pc, delay, status) == (
                        0,
                        0,
                        0xBFC00000,
                        0,
                        0x70400004,
                    )
                if bios and entry_frame is None:
                    # The final ELF segment installs a unique wait loop. Firmware fields
                    # before its appearance are still fully decoded by the strict CLI.
                    marker = w.call(
                        "read_memory",
                        dict(memory_type="ee", address=guest.WAIT, length=32),
                    )
                    if bytes.fromhex(marker["hex"]) != elf.read_bytes()[0x2000:0x2020]:
                        elapsed += n
                        continue
                for ordinal, tick, state in blocks.full_rows(ref):
                    pc, word, _ = struct.unpack_from("<3Q", state)
                    if pc == guest.ENTRY and word == 0x3C0D7000:
                        if not bios:
                            assert (ordinal, tick, word) == (
                                edge["ordinal"],
                                edge["tick"],
                                edge["opcode"],
                            )
                        counts["entry"] += 1
                        if bios:
                            entry_frame = elapsed
                    if bios and not counts["entry"]:
                        continue
                    if pc == guest.VECTOR:
                        sr, cause, epc = struct.unpack_from("<3Q", state, (72 + 12) * 8)
                        assert (
                            sr & 2
                            and (cause & 0x7C) == 0
                            and cause & 0x400
                            and epc == guest.WAIT
                        ), (hex(sr), hex(cause), hex(epc))
                        counts["handler"] += 1
                    if pc == guest.VECTOR + 4:
                        assert struct.unpack_from("<Q", state, (3 + 2 * 13) * 8)[0] & 4
                    if pc == guest.VECTOR + 20:
                        assert not (
                            struct.unpack_from("<Q", state, (3 + 2 * 13) * 8)[0] & 4
                        )
                    if pc == guest.VECTOR + 40:
                        assert word == 0x42000018
                        counts["eret"] += 1
                    if pc == guest.WAIT + 8:
                        sr = struct.unpack_from("<Q", state, (72 + 12) * 8)[0]
                        assert not (sr & 2)
                        counts["foreground"] += 1
                if bios and entry_frame is None:
                    elapsed += n
                    continue
                ram = w.call(
                    "read_memory", dict(memory_type="ee", address=0x300000, length=16)
                )
                handled, resumed, intr, ack = struct.unpack(
                    "<4I", bytes.fromhex(ram["hex"])
                )
                assert (
                    handled == counts["handler"] == counts["eret"]
                    and resumed == counts["foreground"]
                    and handled == resumed
                )
                if handled:
                    assert intr & 4 and not (ack & 4)
                assert abs(handled - (elapsed + n - (entry_frame or 0))) <= 1
                elapsed += n
            assert counts["entry"] == 1
        finally:
            for log in Path(home).rglob("emuLog.txt"):
                shutil.copy2(log, out / "emuLog.txt")
            try:
                if launch:
                    w.call("stop", dict(launch_id=launch["launch_id"]))
            finally:
                w.process.close()
    index = out / "index.jsonl"
    index.write_text(
        "\n".join(
            map(
                json.dumps,
                [
                    dict(
                        origin=first_origin,
                        f_start=absolute_frame,
                        f_end=absolute_frame + a.frames,
                    ),
                    *refs,
                ],
            )
        )
        + "\n"
    )
    receipt = json.loads(
        subprocess.check_output(
            [a.bin / "emucap", "verify-instruction-campaign", index]
        )
    )
    return index, dict(
        edge=edge,
        counts=counts,
        receipt=receipt,
        **({"elf_entry_frame": entry_frame} if bios else {}),
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("bin", "repo", "bios", "output"):
        p.add_argument("--" + k, type=Path, required=True)
    p.add_argument("--native", type=Path)
    p.add_argument(
        "--bios-reset",
        action="store_true",
        help="start before absolute EE ordinal zero in the BIOS at $BFC00000",
    )
    p.add_argument("--controls-only", action="store_true")
    p.add_argument("--keep", action="store_true")
    p.add_argument("--frames", type=int, default=3600)
    p.add_argument("--window", type=int, default=8)
    a = p.parse_args()
    a.output.mkdir()
    elf = a.output / "vblank.elf"
    guest.image(elf)
    if a.controls_only:
        controls = {k: record(a, elf, 1, k) for k in ("consumed", "same-byte-write")}
        controls["reset_vector"] = reset_vector(a, elf)
        (a.output / "controls.json").write_text(json.dumps(controls, indent=2))
        return
    if a.frames < 4 * a.window or not 1 <= a.window <= 8:
        p.error("choose at least four windows, 1 to 8 VSyncs per smaller window")
    with ThreadPoolExecutor(max_workers=2) as pool:
        split = pool.submit(record, a, elf, a.window)
        whole = pool.submit(record, a, elf, 2 * a.window)
        split_index, x = split.result()
        whole_index, y = whole.result()
    # Persist each independently verified receipt even when different BIOS execution prefixes do not match.
    summary = dict(split=x, whole=y)
    path = a.output / "proof.json"
    path.write_text(json.dumps(summary, indent=2))
    compared = subprocess.run(
        [a.bin / "emucap", "compare-instruction-campaigns", split_index, whole_index],
        capture_output=True,
        text=True,
    )
    summary["comparison"] = (
        json.loads(compared.stdout)
        if not compared.returncode
        else {"difference": compared.stderr.strip()}
    )
    path.write_text(json.dumps(summary, indent=2))
    if compared.returncode:
        raise AssertionError(compared.stderr)
    lines = split_index.read_text().splitlines()
    omitted = split_index.with_name("omitted.jsonl")
    omitted.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    negative = subprocess.run(
        [a.bin / "emucap", "verify-instruction-campaign", omitted],
        capture_output=True,
        text=True,
    )
    assert negative.returncode and "seam" in negative.stderr
    summary["rejected_omission"] = negative.stderr.strip()
    assert (
        x["receipt"]["runtime"]["server_build"]
        == y["receipt"]["runtime"]["server_build"]
    )
    path.write_text(json.dumps(summary, indent=2) + "\n")
    if not a.keep:
        for index in (split_index, whole_index):
            shutil.rmtree(index.parent)
        elf.unlink()
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
