"""Verify WonderSwan V30MZ and keypad streams from CPU and frame saves in independent launches."""

import argparse
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

from host_identity import ROOT, file_digest
from state_sections import StateSections

keypad = importlib.import_module("wswan-keypad")
fetch = importlib.import_module("wswan-cartridge-fetch")
SAMPLE = "wswan_keypad_latch_with_cpu"
FENCE = "wswan_keypad_latch_fence"
SAVE = "wswan_save_instruction_fence"
FORMAT = "wswan_keypad_latch_replay_v1"


def cartridge(path):
    addresses = keypad.cartridge(path)
    image = bytearray(path.read_bytes())
    # Repeat the six OUT/IN pairs after a delay. Both frames sample the keys.
    offset = image.index(bytes.fromhex("b020 e6b5 b010 e6b5"), 0x10000)
    code = bytes.fromhex("b9 0004 e2fe e9")
    rel = 0x10004 - (offset + len(code) + 2)
    image[offset : offset + len(code) + 2] = code + rel.to_bytes(
        2, "little", signed=True
    )
    image[-2:] = (sum(image[:-2]) & 65535).to_bytes(2, "little")
    path.write_bytes(image)
    return addresses


def record(w, folder, origin, frames, save=None, plan=None, expected_error=None):
    status = w.call("status")
    assert status["recording_capability"]["poll_replay"] == FORMAT
    start = save is not None
    options = dict(
        origin=origin,
        frames=frames,
        output_root=str(folder),
        event_classes=[
            "frame_boundary",
            fetch.CPU,
            SAVE if start else fetch.FENCE,
            SAMPLE,
            FENCE,
            "frame_completed",
        ],
    )
    if save is not None:
        options["save_start"] = save
    if plan is not None:
        options["poll_replay"] = dict(format=FORMAT, entries=plan)
    result, error = w.call_result(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=status["capability_revision"],
            arguments=options,
        ),
    )
    if expected_error:
        if error:
            reason = str(result)
        else:
            assert result["integrity"] == "unverifiable", result
            reason = json.loads(
                (Path(result["bundle_path"]) / "manifest.json").read_text()
            )["terminal"]["reason"]
        assert expected_error in reason, reason
        return
    assert not error and result["integrity"] == "complete", result
    return dict(
        bundle_path=result["bundle_path"], manifest_sha256=result["manifest_sha256"]
    )


def cli(args, *cmd):
    return json.loads(subprocess.check_output([args.bin / "emucap", *cmd]))


def reject_altered_inputs(args, index):
    # Preserve file lengths and recompute the member and manifest hashes so the semantic checks run.
    ref = json.loads(index.read_text().splitlines()[1])
    bundle = Path(ref["bundle_path"])
    manifest = bundle / "manifest.json"
    original = manifest.read_bytes()
    m = json.loads(original)
    member = next(x for x in m["members"] if x["role"] == "events")
    path = bundle / member["path"]
    lines = path.read_bytes().splitlines(keepends=True)
    for field, cls, closing, why in [
        ("owner_ordinal", SAMPLE, False, "owner or counters differ"),
        ("native_buttons", SAMPLE, False, "native button matrix"),
        ("applied_word", SAMPLE, False, "differs from plan"),
        ("latches", FENCE, True, "closing native counters"),
    ]:
        i, e = next(
            (i, e)
            for i, line in enumerate(lines)
            if (e := json.loads(line))["class"] == cls
            and e["payload"].get("closing", False) == closing
        )
        e["payload"][field] ^= 1
        changed = json.dumps(e, separators=(",", ":")).encode() + b"\n"
        with path.open("wb") as output:
            for j, line in enumerate(lines):
                output.write(changed if i == j else line)
        assert path.stat().st_size == member["bytes"]
        member["sha256"] = file_digest(path)
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        check = subprocess.run(
            [
                args.bin / "emucap",
                "verify-controller-polls",
                bundle,
                "--manifest-sha256",
                file_digest(manifest),
            ],
            capture_output=True,
            text=True,
        )
        assert check.returncode and why in check.stderr, (field, check.stderr)
    with path.open("wb") as output:
        output.writelines(lines)
    manifest.write_bytes(original)


def run(args, folder, phase):
    folder.mkdir()
    rom = folder / "pad.ws"
    addresses = cartridge(rom)
    with keypad.launch(args, folder / "source", rom) as w:
        if phase == "cpu":
            # Park on the first guest OUT. Its latch must belong to dispatch zero.
            w.call("step", dict(unit="instructions", count=4))
        else:
            w.call("step", dict(unit="frames", count=1))
        path = folder / "external.mcs"
        w.call("save_state", dict(path=str(path)))
        parked = cli(args, "inspect-wswan-save", path, "--rom", rom)
        assert parked["source_phase"] == phase
        w.call("load_state", dict(path=str(path)))
        w.call("step", dict(unit="frames", count=1))
        alignment = w.call("get_state")["restored_first_dispatch"]["alignment"]
        start = dict(
            path=str(path),
            sha256=file_digest(path),
            bytes=path.stat().st_size,
            alignment=alignment,
            alignment_frames=0,
        )
        if phase == "cpu":
            assert alignment["pc"] == addresses[0] and alignment["opcode"] == 0xE6

    def campaign(name, spans, plans):
        root = folder / name
        refs = []
        words = []
        with keypad.launch(args, root, rom) as w:
            for i, length in enumerate(spans):
                plan = None if plans is None else plans[i]
                ref = record(
                    w,
                    root,
                    "next_frame_boundary" if i else "external_save_alignment",
                    length,
                    None if i else start,
                    plan,
                )
                refs.append(ref)
                bundle = Path(ref["bundle_path"])
                proof = cli(
                    args,
                    "verify-controller-polls",
                    bundle,
                    "--manifest-sha256",
                    ref["manifest_sha256"],
                )
                assert proof["format"] == "emucap-wswan-keypad-latches-1"
                events = [e for e in fetch.events(bundle) if e["class"] == SAMPLE]
                assert len(events) == proof["polls"] and proof["replayed"] == (
                    0 if plan is None else len(plan)
                )
                selected = [
                    dict(
                        selector=e["payload"]["selector"],
                        controller_word=e["payload"]["applied_word"],
                    )
                    for e in events
                ]
                assert selected and (plan is None or selected == plan)
                if phase == "cpu" and not i:
                    assert events[0]["payload"]["owner_ordinal"] == 0
                # Identical selectors may return different keys at different OUT sites.
                words.append(
                    [
                        dict(
                            selector=e["payload"]["selector"],
                            controller_word=keypad.WORDS[
                                addresses.index(e["payload"]["pc"])
                            ],
                        )
                        for e in events
                    ]
                )
            ram = w.call(
                "read_memory", dict(memory_type="physical", address=0x100, length=12)
            )["hex"]
            if plans is not None:
                assert bytes.fromhex(ram) == bytes(
                    v for v in keypad.WORDS for _ in range(2)
                ), ram
        scope = json.loads(
            (Path(refs[0]["bundle_path"]) / "manifest.json").read_text()
        )["scope"]
        index = root / "index.ndjson"
        index.write_text(
            "".join(
                json.dumps(r) + "\n"
                for r in [
                    dict(
                        origin="external_save_alignment",
                        f_start=scope["f_start"],
                        f_end=scope["f_start"] + sum(spans),
                    ),
                    *refs,
                ]
            )
        )
        return words, index, cli(args, "verify-instruction-campaign", index)

    plans, _, _ = campaign("observed", [1, 1], None)
    _, split, s = campaign("split", [1, 1], plans)
    _, whole, h = campaign("whole", [2], [plans[0] + plans[1]])
    assert (
        s["controller_polls"] == h["controller_polls"]
        and s["instruction_records"] == h["instruction_records"]
    )
    cli(args, "compare-instruction-campaigns", split, whole)
    if phase == "cpu":
        reject_altered_inputs(args, split)
    with keypad.launch(args, folder / "negatives", rom) as w:
        for plan, why in [
            (plans[0][:-1], "selector or length"),
            (plans[0] + plans[0][:1], "counters or supplied plan"),
            (
                [dict(selector=0, controller_word=0)] + plans[0][1:],
                "selector or length",
            ),
        ]:
            record(w, folder, "external_save_alignment", 1, start, plan, why)
        wrong = dict(start, alignment=dict(alignment, opcode=alignment["opcode"] ^ 1))
        record(
            w,
            folder,
            "external_save_alignment",
            1,
            wrong,
            plans[0],
            "first restored WonderSwan opcode",
        )
        record(w, folder, "external_save_alignment", 1, start, plans[0])
    print(
        phase,
        s["instruction_records"],
        "instructions,",
        sum(map(len, plans)),
        "latches; RAM",
        bytes(v for v in keypad.WORDS for _ in range(2)).hex(),
        flush=True,
    )


def pending_interrupt(args, folder):
    # Controlled native frame save. The enabled pending VBlank redirects the first fetch into RAM.
    rom = folder / "interrupt.ws"
    cartridge(rom)
    path = folder / "pending.mcs"
    with keypad.launch(args, folder / "pending-source", rom) as w:
        w.call("step", dict(unit="frames", count=1))
        w.call("save_state", dict(path=str(path)))
    state = StateSections(path.read_bytes())
    order = "big" if state.big_endian else "little"
    fields = state.sections["V30"]
    fields["PSW"] = (int.from_bytes(fields["PSW"], order) | 0x200).to_bytes(2, order)
    state.sections["INTR"].update(IStatus=b"\x40", IEnable=b"\x40", IVectorBase=b"\x20")
    ram = bytearray(state.sections["MEMR"]["RAM"])
    ram[0x98:0x9C] = bytes.fromhex("0004 0000")
    handler = bytes.fromhex("b040 e6b5 e4b5 a20002 f4")
    ram[0x400 : 0x400 + len(handler)] = handler
    state.sections["MEMR"]["RAM"] = ram
    path.write_bytes(state.encode())
    parked = cli(args, "inspect-wswan-save", path, "--rom", rom)
    with keypad.launch(args, folder / "pending-discovery", rom) as w:
        w.call("load_state", dict(path=str(path)))
        w.call("step", dict(unit="frames", count=1))
        actual = w.call("get_state")["restored_first_dispatch"]["alignment"]
    assert (
        actual["pc"] == 0x400 != parked["pc"]
        and actual["clock_tick"] == parked["local_tick"] + 32
    )
    assert actual["content_offset"] is None and actual["opcode"] == 0xB0
    start = dict(
        path=str(path),
        sha256=file_digest(path),
        bytes=path.stat().st_size,
        alignment=actual,
        alignment_frames=0,
    )
    with keypad.launch(args, folder / "pending-record", rom) as w:
        plan = [dict(selector=4, controller_word=0x4A)]
        ref = record(w, folder, "external_save_alignment", 1, start, plan)
        proof = cli(
            args,
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        assert proof["polls"] == proof["replayed"] == 1
        assert (
            w.call(
                "read_memory", dict(memory_type="physical", address=0x200, length=1)
            )["hex"].lower()
            == "4a"
        )
        print(
            "pending IRQ",
            hex(parked["pc"]),
            "to",
            hex(actual["pc"]),
            "at",
            actual["clock_tick"],
            "ticks",
            flush=True,
        )


def stress(args, folder):
    rom = folder / "dense.ws"
    keypad.cartridge(rom)
    with keypad.launch(args, folder / "dense", rom) as w:
        ref = record(w, folder, "reset_release", 1)
        page = keypad.cursor(w)("read_input_polls", dict(limit=1))
        proof = cli(
            args,
            "verify-controller-polls",
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        assert (
            proof["polls"] == page["last_sequence"] > 1024
            and page["dropped_before_cursor"] == proof["polls"] - 1024
        )
        print("dense native/archived latches", proof["polls"], flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--binary", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-ws-joint-") as tmp:
        for phase in ("cpu", "frame"):
            run(args, Path(tmp) / phase, phase)
        pending_interrupt(args, Path(tmp))
        stress(args, Path(tmp))
