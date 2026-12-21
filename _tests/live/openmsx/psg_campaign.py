#!/usr/bin/env python3
"""Check saved Z80/PSG replay against guest RAM across independent split and continuous recordings."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import shutil
import tempfile

from external_save import acquire, launch
from processor_clock import ROOT
from z80_recording import CLASSES

READ = "msx_psg_read"
FENCE = "msx_psg_read_fence"
FORMAT = "msx_psg_poll_replay_v1"


def guest(path):
    code = bytearray.fromhex("f3 21 00 c4 3e 07 d3 a0 3e bf d3 a1")
    loop = 0x4010 + len(code)
    # Select each connector and retain the full CPU bus byte. The first two reads
    # deliberately have the same selector and different replay words.
    anchors = []
    for connector in (0, 1):
        code.extend(
            [
                0x3E,
                15,
                0xD3,
                0xA0,
                0x3E,
                connector << 6,
                0xD3,
                0xA1,
                0x3E,
                14,
                0xD3,
                0xA0,
            ]
        )
        if connector == 0:
            anchors.append(0x4010 + len(code))
            code.extend(bytes.fromhex("db a2 77 23"))  # IN A,($A2); LD (HL),A; INC HL
            code.extend(bytes.fromhex("01 a2 56 ed 78 77 23"))  # BC=$56A2; IN A,(C)
        else:
            code.extend(bytes.fromhex("01 a2 34 ed a2"))  # INI reads $33A2 and advances HL
    code.extend([0x06, 0, 0x10, 0xFE, 0xC3, loop & 255, loop >> 8])
    cart = bytearray(16384)
    cart[:4] = b"AB\x10\x40"
    cart[16 : 16 + len(code)] = code
    path.write_bytes(cart)
    return anchors[0]


def capture(w, req):
    ref, failed = w.call_result(
        "debug",
        dict(
            operation="record_window",
            known_capability_revision=w.call("status")["capability_revision"],
            arguments=req,
        ),
    )
    assert not failed, ref
    return ref


def window_events(ref):
    bundle = Path(ref["bundle_path"])
    m = json.loads((bundle / "manifest.json").read_bytes())
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, (ref, m["terminal"])
    path = next(x["path"] for x in m["members"] if x["role"] == "events")
    with (bundle / path).open() as stream:
        return [
            e["payload"] for line in stream if (e := json.loads(line))["class"] == READ
        ]


def reject_edits(cli, ref):
    source = Path(ref["bundle_path"])
    for field in ("plan", "owner", "sequence", "fixed_bits", "response", "io_address", "address_mode"):
        with tempfile.TemporaryDirectory() as tmp:
            copy = Path(tmp) / source.name
            shutil.copytree(source, copy)
            manifest = copy / "manifest.json"
            data = json.loads(manifest.read_bytes())
            if field == "plan":
                data["request"]["poll_replay"]["entries"][0]["controller_word"] ^= 1
            else:
                member = next(x for x in data["members"] if x["role"] == "events")
                event_path = copy / member["path"]
                changed = False
                with (source / member["path"]).open("rb") as original, event_path.open(
                    "wb"
                ) as out:
                    for line in original:
                        e = json.loads(line)
                        closing = e["class"] == FENCE and e["payload"].get("closing")
                        if not changed and (
                            closing if field == "sequence" else e["class"] == READ
                        ):
                            e["payload"][field] ^= 0x100 if field == "io_address" else 1
                            line = json.dumps(e, separators=(",", ":")).encode() + b"\n"
                            changed = True
                        out.write(line)
                assert changed
                member["bytes"] = data["counters"]["bytes"] = event_path.stat().st_size
                member["sha256"] = hashlib.sha256(event_path.read_bytes()).hexdigest()
            manifest.write_text(json.dumps(data, separators=(",", ":")))
            result = subprocess.run(
                [
                    cli,
                    "verify-controller-polls",
                    copy,
                    "--manifest-sha256",
                    hashlib.sha256(manifest.read_bytes()).hexdigest(),
                ],
                capture_output=True,
                text=True,
            )
            assert result.returncode and (
                "PSG" in result.stderr or "IN immediate" in result.stderr
            ), (field, result.stderr)


def check_failed_plans(args, cart, save, entries):
    folder = args.output / "failed-plans"
    with launch(args, folder, cart) as w:
        req = dict(origin="external_save_alignment", frames=1, save_start=save,
                   event_classes=[*CLASSES, READ, FENCE], output_root=str(folder))
        swapped = [dict(entries[0], selector=1 - entries[0]["selector"]), *entries[1:]]
        for plan in (entries[:-1], swapped, [*entries, entries[-1]]):
            req["poll_replay"] = dict(format=FORMAT, entries=plan)
            ref = capture(w, req)
            assert ref["integrity"] == "unverifiable", ref
            manifest = json.loads((Path(ref["bundle_path"]) / "manifest.json").read_bytes())
            assert "PSG" in manifest["terminal"]["reason"], manifest["terminal"]
            assert manifest["cleanup"]["hooks"] == "released" and w.call("status")["state"] == "frozen"
            req["poll_replay"]["entries"] = entries
            recovered = window_events(capture(w, req))
            assert [(r["selector"], r["controller_word"]) for r in recovered] == [
                (e["selector"], e["controller_word"]) for e in entries
            ]


def run(args):
    cart = args.output / "guest.rom"
    args.pc = guest(cart)
    args.content = cart
    save, old_cart = acquire(args, cart)
    if old_cart.exists():
        old_cart.rename(old_cart.with_suffix(".closed"))
    plans = []
    indices = []
    for label, parts in (("observe", (1, 1)), ("split", (1, 1)), ("whole", (2,))):
        folder = args.output / label
        refs = []
        responses = []
        with launch(args, folder, cart) as w:
            cap = w.call("status")["recording_capability"]
            assert cap["poll_replay"] == FORMAT
            for i, frames in enumerate(parts):
                req = dict(
                    origin="next_frame_boundary" if i else "external_save_alignment",
                    frames=frames,
                    event_classes=[*CLASSES, READ, FENCE],
                    output_root=str(folder),
                )
                if not i:
                    req["save_start"] = save
                if label != "observe":
                    entries = plans[i] if label == "split" else plans[0] + plans[1]
                    req["poll_replay"] = dict(format=FORMAT, entries=entries)
                ref = capture(w, req)
                rows = window_events(ref)
                assert {r["address_mode"] for r in rows} == {0, 1, 2}
                for r in rows:
                    if r["address_mode"] in (1, 2):
                        assert r["io_address"] == {1: 0x56A2, 2: 0x33A2}[r["address_mode"]]
                if not i:
                    assert rows[0]["owner"] == 0
                if label == "observe":
                    assert all(not r["replayed"] for r in rows)
                    plans.append(
                        [
                            dict(
                                selector=r["selector"],
                                controller_word=(7 + len(responses) * 13 + j * 13) & 63,
                            )
                            for j, r in enumerate(rows)
                        ]
                    )
                else:
                    assert all(r["replayed"] for r in rows)
                    assert [(r["selector"], r["controller_word"]) for r in rows] == [
                        (e["selector"], e["controller_word"]) for e in entries
                    ]
                receipt = json.loads(
                    subprocess.check_output(
                        [
                            args.bin / "emucap",
                            "verify-controller-polls",
                            ref["bundle_path"],
                            "--manifest-sha256",
                            ref["manifest_sha256"],
                        ]
                    )
                )
                assert receipt["polls"] == len(rows) and receipt["replayed"] == (
                    len(rows) if label != "observe" else 0
                )
                if req.get("poll_replay") is not None:
                    assert (
                        receipt["declared_poll_replay_sha256"]
                        == hashlib.sha256(
                            json.dumps(
                                req["poll_replay"], separators=(",", ":")
                            ).encode()
                        ).hexdigest()
                    )
                if label == "whole":
                    reject_edits(args.bin / "emucap", ref)
                responses.extend(r["response"] for r in rows)
                # A frame can close between IN and LD (HL),A. At the end of
                # the campaign only advance through that store if it is still pending.
                if i + 1 == len(parts):
                    for _ in range(3):
                        state = w.call("get_state")["state"]
                        if state["HL"] == 0xC400 + len(responses):
                            break
                        w.call("step", dict(unit="instructions", count=1))
                    ram = w.call(
                        "read_memory",
                        dict(
                            memory_type="memory", address=0xC400, length=len(responses)
                        ),
                    )
                    assert bytes.fromhex(ram["hex"]) == bytes(responses), (
                        ram,
                        rows[-2:],
                    )
                refs.append({k: ref[k] for k in ("bundle_path", "manifest_sha256")})
            if label != "observe":
                start = save["alignment"]["vdp_frame"]
                index = folder / "campaign.jsonl"
                index.write_text(
                    "".join(
                        json.dumps(row) + "\n"
                        for row in [
                            dict(
                                origin="external_save_alignment",
                                f_start=start,
                                f_end=start + 2,
                            ),
                            *refs,
                        ]
                    )
                )
                indices.append(index)
    check_failed_plans(args, cart, save, plans[0])
    result = json.loads(
        subprocess.check_output(
            [args.bin / "emucap", "compare-instruction-campaigns", *indices]
        )
    )
    for side in ("first", "second"):
        polls = result[side]["controller_polls"]
        assert polls["polls"] == polls["replayed"] == sum(map(len, plans))
    print(
        args.system,
        result["first"]["instruction_records"],
        list(map(len, plans)),
        result["dispatch_sha256"],
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--firmware", type=Path)
    parser.add_argument(
        "--system", choices=("msx", "msx1", "msx2", "msx2p"), required=True
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-msx-psg-campaign-") as temp:
        args.output = Path(temp)
        run(args)
