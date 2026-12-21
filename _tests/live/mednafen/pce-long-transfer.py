"""Compare two reset-origin HuCard campaigns across resumable transfers and real VDC IRQs."""

import argparse
from collections import Counter
import hashlib
import importlib
import json
from pathlib import Path
import shutil

irq = importlib.import_module("pce-irq-archive")
rti = importlib.import_module("pce-rti-archive")
guest = importlib.import_module("pce-accepted-irqs")


def cartridge(path):
    image = bytearray(32768)
    # MPR0 = I/O, MPR1 = 8 KiB WRAM. Stack, counters and block destinations are disjoint.
    main = bytearray.fromhex("78 54 a9ff 5301 a9f8 5302 a2ff 9a 9c0020 9c0120 9c0220")
    main += bytes.fromhex("0305 1308 2300 ad0000 a905 8d0214 58")
    loop = 0xE000 + len(main)
    # TAI fills $2800..3fff with two alternating ROM bytes; TIA publishes to two RAM bytes.
    # TII copies 512 bytes to the distinct $2200..23ff destination.
    main += bytes.fromhex("f300e600280018 e3002800240018 73002800220002 ee0220")
    main += bytes([0x4C]) + loop.to_bytes(2, "little")
    image[: len(main)] = main
    handler = bytes.fromhex("ad0000 ee0020 d003 ee0120 40")
    image[0x100 : 0x100 + len(handler)] = handler
    image[0x600:0x602] = bytes.fromhex("a53c")
    image[0x1FF8:0x1FFA] = bytes.fromhex("00e1")
    image[0x1FFE:0x2000] = bytes.fromhex("00e0")
    path.write_bytes(image)
    return loop


def campaign(a, label, width):
    out = a.output / label
    out.mkdir()
    cart = out / "transfer.pce"
    loop = cartridge(cart)
    env = irq.host_environment(
        None,
        EMUCAP_PORT=str(irq.free_port()),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_REPO_ROOT=str(a.repo),
    )
    w = irq.Witness(out, env, a.bin / "emucap-mcp")
    index = out / "index.jsonl"
    counts = Counter()
    first = None
    next_transfer = 0
    pending_transfer_frame = None
    launch = None
    try:
        w.process.initialize()
        launch = w.launch_frozen("pce", cart)
        irq.verify_launch(launch, None)
        revision = w.call("status")["capability_revision"]
        with index.open("w") as stream:
            print(
                json.dumps(dict(origin="reset_release", f_start=0, f_end=a.frames)),
                file=stream,
            )
            for start in range(0, a.frames, width):
                args = dict(
                    frames=min(width, a.frames - start),
                    output_root=str(out),
                    origin="next_frame_boundary" if start else "reset_release",
                    event_classes=irq.CLASSES + [rti.EVENT, rti.FENCE],
                )
                res = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        arguments=args,
                        known_capability_revision=revision,
                    ),
                )
                assert res["integrity"] == "complete" and res["dropped"] == 0
                bundle = Path(res["bundle_path"])
                irq.verify_bundle_host(bundle, launch)
                print(
                    json.dumps({k: res[k] for k in ("bundle_path", "manifest_sha256")}),
                    file=stream,
                )
                for member in sorted((bundle / "events").glob("*.ndjson")):
                    for line in member.read_text().splitlines():
                        event = json.loads(line)
                        p = event["payload"]
                        if event["class"] == irq.CPU:
                            if pending_transfer_frame is not None:
                                if event["frame"] > pending_transfer_frame:
                                    counts["transfer_cross_frame"] += 1
                                pending_transfer_frame = None
                            if first is None:
                                first = [
                                    p["ordinal"],
                                    p["pc"],
                                    p["opcode"],
                                    event["clock"]["tick"],
                                ]
                                assert first[:3] == [0, 0xE000, 0x78]
                            if p["pc"] in (loop, loop + 7, loop + 14):
                                op = {loop: 0xF3, loop + 7: 0xE3, loop + 14: 0x73}[
                                    p["pc"]
                                ]
                                assert (
                                    p["opcode"] == op
                                    and p["speed"] == 0
                                    and p["mpr1"] == 0xF8
                                )
                                assert op == (0xF3, 0xE3, 0x73)[next_transfer]
                                next_transfer = (next_transfer + 1) % 3
                                counts[hex(op)] += 1
                                pending_transfer_frame = event["frame"]
                            if p["pc"] == loop + 21:
                                counts["iterations"] += 1
                        elif event["class"] == irq.IRQ:
                            assert p["vector"] == 0xFFF8 and p["handler_pc"] == 0xE100
                            counts["irq"] += 1
                        elif event["class"] == rti.EVENT:
                            assert p["pc"] == 0xE10B and p["restored_pc"] in (
                                loop,
                                loop + 7,
                                loop + 14,
                                loop + 21,
                                loop + 24,
                            )
                            counts["rti"] += 1
        ram = guest.ram(w, 0, 3)
        pair = guest.ram(w, 0x400, 2)
        fill = guest.ram(w, 0x800, 4096) + guest.ram(w, 0x1800, 2048)
        copied = guest.ram(w, 0x200, 512)
        assert int.from_bytes(ram[:2], "little") == counts["irq"] == counts["rti"] > 0
        assert ram[2] == counts["iterations"] % 256 and counts["iterations"] > 0
        assert (
            pair == bytes.fromhex("a53c")
            and fill == pair * 3072
            and copied == pair * 256
        )
        assert counts["transfer_cross_frame"] > 0
    finally:
        if launch:
            w.call("stop", dict(launch_id=launch["launch_id"]))
        w.process.close()
    receipt = irq.public(a.bin / "emucap", "verify-instruction-campaign", index)
    return index, dict(
        counts=dict(counts),
        first=first,
        ram=ram.hex(),
        pair=pair.hex(),
        fill_sha256=hashlib.sha256(fill).hexdigest(),
        copy_sha256=hashlib.sha256(copied).hexdigest(),
        receipt=receipt,
        host=launch["host_build"]["binary_sha256"],
        rom=irq.file_digest(cart),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for k in ("repo", "bin", "output"):
        parser.add_argument("--" + k, type=Path, required=True)
    parser.add_argument("--frames", type=int, default=3600)
    parser.add_argument("--window", type=int, default=120)
    a = parser.parse_args()
    assert a.frames >= 4 * a.window and a.window > 0
    a.output.mkdir()
    left, x = campaign(a, "split", a.window)
    right, y = campaign(a, "whole", 2 * a.window)
    cli = a.bin / "emucap"
    comparison = irq.public(cli, "compare-instruction-campaigns", left, right)
    assert all(x[k] == y[k] for k in x if k != "receipt")
    lines = left.read_text().splitlines()
    first_bundle = Path(json.loads(lines[1])["bundle_path"])
    forgeries = rti.forge(cli, first_bundle, left.parent)
    missing = left.with_name("omitted.jsonl")
    missing.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    rejection = irq.public(cli, "verify-instruction-campaign", missing, failure=True)
    assert "seam" in rejection
    (a.output / "proof.json").write_text(
        json.dumps(
            dict(
                split=x,
                whole=y,
                comparison=comparison,
                rejection=rejection,
                forgeries=forgeries,
            ),
            indent=2,
        )
        + "\n"
    )
    for name in ("split", "whole"):
        shutil.rmtree(a.output / name)


if __name__ == "__main__":
    main()
