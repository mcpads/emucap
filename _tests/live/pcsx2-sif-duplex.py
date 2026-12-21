"""Join both SIF FIFOs by native event order and check IOP padding against guest EE RAM."""

import argparse, json, os, struct, tempfile
from collections import Counter
from pathlib import Path
from observation_speed import Witness, free_port
from pcsx2_sif1_guest import EE_PACKET, EE_RESULT, IOP_BUFFER, fixture

EE_ACK = 0x302000


def collect(before, result):
    assert (
        before["epoch"] == result["epoch"]
        and result["first"] <= before["next"] < result["next"]
    )
    edges = {}
    for side in (0, 1):
        for snapshot in (before, result):
            edges.update(
                {(side, r["sequence"]): r for r in snapshot[f"sif{side}"]["events"]}
            )
    order = {}
    words = {}
    pad = []
    kinds = Counter()
    for bind in [*before["order"], *result["order"]]:
        key = bind["channel"], bind["sequence"]
        edge = edges[key]
        i = bind["order"]
        order[key] = i
        if i < before["next"]:
            continue
        ch = bind["channel"]
        kinds[edge["kind"]] += 1
        if edge["kind"] in (
            "ee_payload_read",
            "iop_payload_read",
            "ee_tag_read",
            "iop_tag_read",
        ):
            src = (ch, edge["source_sequence"])
            paired = edges[src]
            assert (
                paired["slot"] == edge["slot"]
                and paired["word"] == edge["word"]
                and order[src] < i
            )
            if edge["kind"] in ("ee_payload_read", "iop_payload_read"):
                dest = EE_ACK if ch == 0 else IOP_BUFFER
                offset = edge["address"] - dest
                assert offset in (0, 4, 8, 12)
                if ch == 0 and offset == 12:
                    assert (
                        paired["kind"] == "iop_padding_write"
                        and paired["address"] is None
                    )
                    pad.append(edge["word"])
                else:
                    assert (
                        paired["address"]
                        == (IOP_BUFFER if ch == 0 else EE_PACKET + 16) + offset
                    )
                if offset == 0:
                    words.setdefault(edge["word"], {})[ch] = (order[src], i)
    paths = []
    for value, chain in words.items():
        if len(chain) == 2:
            a, b = chain[1]
            c, d = chain[0]
            assert a < b < c < d
            paths.append(dict(word=value, order=[a, b, c, d]))
    assert paths and pad and all(v == 0 for v in pad)
    return dict(
        edges=result["next"] - before["next"],
        kind_counts=kinds,
        round_trips=paths,
        padding_words=pad,
        epoch=result["epoch"],
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "bios", "native", "output"):
        ap.add_argument("--" + k, type=Path, required=k != "native")
    a = ap.parse_args()
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    game = out / "sif.elf"
    fixture(game, return_dma=True)
    with tempfile.TemporaryDirectory(prefix="sd-", dir="/tmp") as h:
        env = dict(
            os.environ,
            EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_EMU_HOME=h,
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

            def snapshot():
                r = w.call("get_state")
                bus = r["sif_dma"]
                old = r["sif1_dma"]
                assert (
                    old["next"] == bus["sif1"]["next"] and old["epoch"] == bus["epoch"]
                )
                return bus

            for _ in range(10):
                w.call("step", dict(unit="frames", count=10))
                if ram()[1] >> 16 == 0x51F1:
                    break
            data = dict(
                ram=[ram()], windows=[], server=w.call("status").get("server_build")
            )
            before = snapshot()
            state = out / "echo.p2s"
            w.call("save_state", dict(path=str(state)))
            for _ in range(4):
                w.call("step", dict(unit="frames", count=1))
                after = snapshot()
                data["windows"].append(collect(before, after))
                before = after
            data["ram"].append(ram())
            for v in data["ram"]:
                assert v[1:3] == v[3:5] == v[5:7] and v[7:] == (0x87FEDCBA, 0), v
            w.call("step", dict(unit="frames", count=8))
            after = snapshot()
            assert after["first"] > before["next"]
            w.call("load_state", dict(path=str(state)))
            restored = snapshot()
            assert restored["next"] == 0 and restored["epoch"] > before["epoch"]
            data.update(
                expired=[before["next"], after["first"]],
                restore_epoch=[before["epoch"], restored["epoch"]],
            )
            (out / "proof.json").write_text(json.dumps(data, indent=2) + "\n")
        finally:
            try:
                if session:
                    w.call("stop", dict(launch_id=session["launch_id"]))
            finally:
                w.process.close()


if __name__ == "__main__":
    main()
