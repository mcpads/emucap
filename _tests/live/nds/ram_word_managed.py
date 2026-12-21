"""Name the DMA or CPU writer of main RAM bytes that both DS CPUs then execute."""

import argparse
import json
import os
from pathlib import Path
import tempfile

from dma_executable import program
from dma_fixture import channels
from processor_clock import ROOT, Witness, cartridge, free_port

OPERATION = "nds_main_ram_writer"


def run(binaries, work):
    cart = work / "word.nds"
    cartridge(
        cart,
        [program(cpu, ch, width, src, dst) for cpu, ch, width, src, dst, _ in channels()],
    )
    env = dict(
        os.environ,
        EMUCAP_REPO_ROOT=str(ROOT),
        EMUCAP_PORT=str(free_port()),
        EMUCAP_EMU_HOME=str(work / "home"),
    )
    for key in ("EMUCAP_DESMUME_BIN", "EMUCAP_NDS_BRIDGE_BIN"):
        env.pop(key, None)
    w = Witness(work, env, binaries / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call(
            "launch",
            dict(system="nds", content_path=str(cart), display=False, sound=False),
        )
        status = w.call("status")
        if status["state"] != "frozen":
            w.call("pause")
        assert OPERATION in status["methods"], status["methods"]
        revision = status["capability_revision"]

        def writer(action, error=False, **arguments):
            return w.call(
                "debug",
                dict(
                    operation=OPERATION,
                    known_capability_revision=revision,
                    arguments=dict(arguments, action=action),
                ),
                error=error,
            )

        def frame():
            w.call("step", dict(unit="frames", count=1))

        frame()
        result = {}
        for cpu, ch, width, src, dst, _ in channels():
            name = ("arm9", "arm7")[cpu]
            opening = writer("start", address=dst, capacity=64)
            assert "active" in str(writer("start", error=True, address=dst, capacity=64))
            frame()
            receipt = writer("finish")
            assert receipt["opening"] == opening and receipt["omitted"] == 0, receipt
            runs = [e for e in receipt["executions"] if e["address"] == dst]
            assert [e["cpu"] for e in runs] == [name] * 3, runs
            assert [e["opcode"] & 255 for e in runs] == [7, 7, 9], runs
            assert [e["width"] for e in runs] == [width] * 3
            lanes = [e["service"]["bytes"] for e in runs]
            for execution, lane in zip(runs, lanes, strict=True):
                assert not execution["fetched_before_interval"]
                assert execution["service"]["tick"] <= execution["tick"]
                assert [b["value"] for b in lane] == list(
                    execution["opcode"].to_bytes(width, "little")
                )
            first = lanes[0][0]["writer"]
            assert (first["actor"], first["channel"], first["source"]) == ("dma", ch, src)
            assert all(b["writer"] == first for b in lanes[0])
            # The second DMA rewrote only one halfword of the ARM9 word.
            rewritten = lanes[1][0 if cpu else 2]["writer"]
            assert (rewritten["actor"], rewritten["source"]) == ("dma", src + 16)
            if not cpu:
                assert lanes[1][0]["writer"] == first
            store = lanes[2][0]["writer"]
            assert store["actor"] == "cpu_instruction" and store["cpu"] == name
            assert (store["width"], store["value"]) == (1, 9) and store["dispatch"]["pc"]
            result[name] = receipt

        target = channels()[0][4]
        writer("start", address=target, capacity=1)
        frame()
        assert "invalidated" in str(writer("finish", error=True))
        writer("start", address=target, capacity=64)
        current = w.call(
            "read_memory", dict(memory_type="arm9", address=target, length=1)
        )["hex"]
        w.call("write_memory", dict(memory_type="arm9", address=target, hex=current))
        assert "invalidated" in str(writer("finish", error=True))
        save = work / "word.state"
        w.call("save_state", dict(path=str(save)))
        writer("start", address=target, capacity=64)
        w.call("load_state", dict(path=str(save)))
        assert "invalidated" in str(writer("finish", error=True))
        writer("start", address=target, capacity=64)
        assert writer("cancel") == {"cancelled": True}
        assert "no active" in str(writer("finish", error=True))
        writer("start", error=True, address=target + 1, capacity=64)
        writer("start", error=True, address=0x03000000, capacity=64)
        return dict(
            server=status["server_build"],
            host=launch.get("host_build"),
            receipts=result,
        )
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--output", type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="nds-ram-writer-") as tmp:
        report = run(a.bin.resolve(), Path(tmp))
    text = json.dumps(report)
    if a.output:
        a.output.write_text(text)
    print(text)
