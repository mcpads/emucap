"""Record SIF bursts that overwrite the 128-word diagnostic in a single field."""

import argparse
from importlib import import_module
import hashlib
import json
import shutil
import os
from pathlib import Path
import struct
import subprocess
import tempfile
from observation_speed import Witness, free_port
from instruction_block import decoded_rows
from pcsx2_sif1_guest import fixture
from pcsx2_vu0_guest import EE_RESULT

debug = import_module("pcsx2-ee-marked").debug
CLASSES = [
    "frame_boundary",
    "ps2_sif_fifo_word",
    "ps2_sif_fifo_fence",
    "frame_completed",
]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "native", "output"):
        p.add_argument("--" + k, type=Path, required=k != "native")
    p.add_argument(
        "--joint",
        action="store_true",
        help="Record both complete CPU lanes in the same native fields",
    )
    a = p.parse_args()
    lanes = (
        [
            f"ps2_{cpu}_instruction_{kind}"
            for cpu in ("ee", "iop")
            for kind in ("block", "fence")
        ]
        if a.joint
        else []
    )
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    game = out / "burst.elf"
    fixture(game, return_dma=True, delay=0x10000)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="sfarc-") as home:
        env = dict(
            os.environ,
            EMUCAP_EMU_HOME=home,
            EMUCAP_PORT=str(free_port()),
            EMUCAP_REPO_ROOT=str(a.repo),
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
                    content_path=str(game),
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
                    "<9I",
                    bytes.fromhex(
                        w.call(
                            "read_memory",
                            dict(memory_type="ee", address=EE_RESULT, length=36),
                        )["hex"]
                    ),
                )

            for _ in range(12):
                w.call("step", dict(unit="frames", count=10))
                if ram()[5] >> 16 == 0x51F1:
                    break
            assert ram()[5] >> 16 == 0x51F1
            state = out / "basis.p2s"
            w.call("save_state", dict(path=str(state)))

            def capture(n, limit=16000, fail=False):
                return debug(
                    w,
                    "record_window",
                    dict(
                        origin="next_frame_boundary",
                        frames=n,
                        event_classes=CLASSES + lanes,
                        output_root=str(out),
                        limits={
                            "max_events": limit,
                            **(
                                {"max_bytes": 1024 * 1024 * 1024, "max_host_ms": 120000}
                                if a.joint
                                else {}
                            ),
                        },
                    ),
                    fail=fail,
                )

            def verify(refs, start, frames, success=True):
                inp = "".join(
                    json.dumps({k: r[k] for k in ("bundle_path", "manifest_sha256")})
                    + "\n"
                    for r in refs
                )
                result = subprocess.run(
                    [
                        a.bin / "emucap",
                        "verify-ps2-sif-campaign",
                        *(["--require-cpu-lanes"] if a.joint else []),
                        "--start",
                        str(start),
                        "--frames",
                        str(frames),
                    ],
                    input=inp,
                    capture_output=True,
                    text=True,
                )
                assert (result.returncode == 0) == success, (
                    result.stdout,
                    result.stderr,
                )
                return json.loads(result.stdout) if success else result.stderr.strip()

            def forge(ref, start, field):
                with tempfile.TemporaryDirectory(dir=out) as folder:
                    src = Path(ref["bundle_path"])
                    dst = Path(folder) / src.name
                    shutil.copytree(src, dst)
                    manifest = dst / "manifest.json"
                    m = json.loads(manifest.read_bytes())
                    member = next(v for v in m["members"] if v["role"] == "events")
                    path = dst / member["path"]
                    digest = hashlib.sha256()
                    size = 0
                    target_next = None
                    changed = False
                    with (
                        (src / member["path"]).open("rb") as original,
                        path.open("wb") as output,
                    ):
                        for line in original:
                            e = json.loads(line)
                            d = e["payload"]
                            if (
                                field == "word"
                                and not changed
                                and e["class"] == CLASSES[1]
                                and d["role"] == 3
                                and d["source_ticket"] > 128
                            ):
                                d["word"] ^= 1
                                changed = True
                            elif (
                                field == "counter"
                                and not changed
                                and e["class"] == CLASSES[2]
                                and d["closing"]
                            ):
                                d["sif0_writes"] += 1
                                changed = True
                            elif field == "cpu_anchor" and e["class"] == CLASSES[1]:
                                if target_next is None:
                                    target_next = d["ee_next"]
                                if d["ee_next"] == target_next:
                                    d["ee_opcode"] ^= 1
                                    changed = True
                            elif (
                                field == "iop_count"
                                and not changed
                                and e["class"] == "ps2_iop_instruction_fence"
                                and d["closing"]
                            ):
                                d["ordinal"] += 1
                                changed = True
                            data = json.dumps(e, separators=(",", ":")).encode() + b"\n"
                            output.write(data)
                            digest.update(data)
                            size += len(data)
                    assert changed
                    member.update(bytes=size, sha256=digest.hexdigest())
                    m["counters"]["bytes"] = size
                    manifest.write_text(json.dumps(m, separators=(",", ":")))
                    why = verify(
                        [
                            dict(
                                bundle_path=str(dst),
                                manifest_sha256=hashlib.sha256(
                                    manifest.read_bytes()
                                ).hexdigest(),
                            )
                        ],
                        start,
                        1,
                        False,
                    )
                    expected = {
                        "word": "actual producing word",
                        "counter": "independent native FIFO counters",
                        "cpu_anchor": "actual CPU decode",
                        "iop_count": "processor closing count",
                    }
                    assert expected[field] in why, why
                    return why

            proof = {"server": w.call("status")["server_build"]}
            # Each restored execution enters a new native epoch. Compare actual
            # native and guest data after excluding only that generation label.
            runs = []
            for partition in ((1, 1), (2,)):
                w.call("load_state", dict(path=str(state)))
                refs = [capture(n) for n in partition]
                manifests = [
                    json.loads((Path(r["bundle_path"]) / "manifest.json").read_text())
                    for r in refs
                ]
                start = manifests[0]["scope"]["f_start"]
                receipt = verify(refs, start, 2)
                rows = []
                for ref, m in zip(refs, manifests):
                    events = next(v for v in m["members"] if v["role"] == "events")
                    with (Path(ref["bundle_path"]) / events["path"]).open(
                        "rb"
                    ) as event_file:
                        for line in event_file:
                            ev = json.loads(line)
                            if ev["class"] == CLASSES[1]:
                                item = ev["payload"].copy()
                                del item["epoch"]
                                rows.append(item)
                tail = w.call("get_state")["sif_dma"]
                assert (
                    len(rows) == receipt["fifo_words"] > 256
                    and len(tail["order"]) == 128
                    and tail["first"] > rows[0]["ordinal"]
                )
                assert sum(x["role"] == 5 for x in rows) > 0
                if len(refs) == 2:
                    proof["forged"] = {
                        k: forge(refs[0], start, k)
                        for k in (
                            ("word", "counter", "cpu_anchor", "iop_count")
                            if a.joint
                            else ("word", "counter")
                        )
                    }
                    proof["wrong_order"] = verify(list(reversed(refs)), start, 2, False)
                proof[str(partition)] = {
                    "receipt": receipt,
                    "refs": [r["manifest_sha256"] for r in refs],
                    "tail_first": tail["first"],
                }
                runs.append((rows, ram()))
            assert runs[0] == runs[1]
            assert (
                proof["(1, 1)"]["receipt"]["words_and_anchors_sha256"]
                == proof["(2,)"]["receipt"]["words_and_anchors_sha256"]
            )
            if a.joint:
                lanes_a = proof["(1, 1)"]["receipt"]["cpu_lanes"]
                lanes_b = proof["(2,)"]["receipt"]["cpu_lanes"]
                assert lanes_a == lanes_b and all(
                    lanes_a[k]["matched_distinct_anchors"] > 0 for k in ("ee", "iop")
                )
            proof["instruction_archives"] = {}
            for cpu, width, opcode_offset in (
                () if a.joint else (("ee", 292, 8), ("iop", 133, 4))
            ):
                w.call("load_state", dict(path=str(state)))
                # EE exposes the exact restored field immediately; SIF and IOP
                # first re-establish their VSync fence by advancing one guest field.
                if cpu == "ee":
                    w.call("step", dict(unit="frames", count=1))
                block = f"ps2_{cpu}_instruction_block"
                ref = debug(
                    w,
                    "record_window",
                    dict(
                        origin="next_frame_boundary",
                        frames=2,
                        event_classes=[
                            "frame_boundary",
                            block,
                            f"ps2_{cpu}_instruction_fence",
                            "frame_completed",
                        ],
                        output_root=str(out),
                        limits={"max_host_ms": 120000},
                    ),
                )
                strict = json.loads(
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
                needed = {
                    r[cpu + "_next"] - 1: (
                        r[cpu + "_pc"],
                        r[cpu + "_opcode"],
                        r[cpu + "_tick"],
                    )
                    for r in runs[0][0]
                }
                matches = {}
                for event in import_module("pcsx2-ee-blocks").events(ref, block):
                    p = event["payload"]
                    if not any(
                        p["ordinal"] <= n < p["ordinal"] + p["rows"] for n in needed
                    ):
                        continue
                    for n, tick, cells in decoded_rows(event, width):
                        if n in needed:
                            matches[n] = (
                                int.from_bytes(cells[:4], "little"),
                                int.from_bytes(
                                    cells[opcode_offset : opcode_offset + 4], "little"
                                ),
                                tick,
                            )
                assert matches == needed, (
                    cpu,
                    len(matches),
                    len(needed),
                    list(set(needed) - matches.keys())[:4],
                )
                proof["instruction_archives"][cpu] = {
                    "unique_anchors": len(matches),
                    "instructions": strict["instruction_records"],
                    "manifest": ref["manifest_sha256"],
                }
            low = capture(1, 16)
            assert (
                low["execution_outcome"] == "loss_detected"
                and low["integrity"] == "unverifiable"
                and low["cleanup"]["hooks"] == "released"
            ), low
            proof["overflow"] = {
                k: low[k]
                for k in (
                    "integrity",
                    "execution_outcome",
                    "cleanup",
                    "events",
                    "dropped",
                )
            }
            m = json.loads((Path(low["bundle_path"]) / "manifest.json").read_bytes())
            proof["overflow"]["offline_rejection"] = verify(
                [low], m["scope"]["f_start"], 1, False
            )
            # The native lease must be reusable immediately after an overflow.
            ref = capture(1)
            proof["post_loss_manifest"] = ref["manifest_sha256"]
            proof["guest_ram"] = runs[0][1]
            (out / "proof.json").write_text(json.dumps(proof, indent=2) + "\n")
        finally:
            try:
                if session:
                    w.call("stop", dict(launch_id=session["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
