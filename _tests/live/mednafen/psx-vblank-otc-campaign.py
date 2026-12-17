"""Compare cold PS-X EXE boot, ordering-table DMA and VBlank COP0 service."""

import argparse
import importlib
import json
from pathlib import Path
import struct
import sys
import tempfile
from time import monotonic

from host_identity import file_digest, host_environment, verify_launch

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parent))
import campaign_stream
from observation_speed import Witness, free_port

cart = importlib.import_module("psx-exe-fetch")
cop = cart.cop
archive = importlib.import_module("psx-cop0-archive")
ENTRY = 0xA0010000
VECTOR = 0xBFC00180
RAM = 0x1000
OT_END = 0x17FFFC
WORDS = 65535


def fixture(root, masked):
    exe, fw = cart.firmware(root)

    def lw(reg, base, offset):
        return 0x8C000000 | base << 21 | reg << 16 | offset

    # The firmware's first instruction enters the actual PS-X EXE loader.
    # Its BEV exception vector uses k0/k1 and saves source/controller/return evidence.
    handler = [
        lw(26, 17, 0),
        lw(27, 17, 4),
        cop.sw(26, 16, 8),
        cop.sw(27, 16, 12),
        cop.mf(26, 13),
        cop.mf(27, 12),
        cop.sw(26, 16, 16),
        cop.sw(27, 16, 20),
        cop.mf(27, 14),
        lw(26, 16, 4),
        cop.sw(27, 16, 24),
        0x275A0001,
        cop.sw(26, 16, 4),
        cop.sw(0, 17, 0),
        cop.jr(27),
        cop.RFE,
    ]
    for bios in fw.glob("*.bin"):
        raw = bytearray(bios.read_bytes())
        struct.pack_into(f"<{len(handler)}I", raw, 0x180, *handler)
        bios.write_bytes(raw)
    setup = (
        cop.imm(16, 0xA0000000 + RAM)
        + cop.imm(17, 0xBF801070)
        + cop.imm(18, 0xBF8010E0)
    )
    setup += cop.imm(19, OT_END) + cop.imm(20, WORDS) + cop.imm(21, 0x11000002)
    setup += cop.imm(8, 0x51F0) + [cop.sw(8, 16, 0), cop.sw(0, 16, 4), cop.sw(0, 17, 0)]
    setup += cop.imm(8, 0 if masked else 1) + [cop.sw(8, 17, 4)]
    setup += cop.imm(8, 0x00400401) + [cop.mt(8, 12)]
    loop = ENTRY + len(setup) * 4
    code = setup + [
        cop.sw(19, 18, 0),
        cop.sw(20, 18, 4),
        cop.sw(21, 18, 8),
        0x1000FFFC,
        0,
    ]
    data = bytearray(exe.read_bytes())
    struct.pack_into("<4I", data, 0x10, ENTRY, 0, ENTRY, 0x800)
    struct.pack_into(f"<{len(code)}I", data, 0x800, *code)
    exe.write_bytes(data)
    return exe, fw, loop, len(handler)


def ram(w, addr, count):
    v = w.call("read_memory", dict(memory_type="ram", address=addr, length=4 * count))
    return struct.unpack(f"<{count}I", bytes.fromhex(v["hex"]))


def run(a):
    cli = a.bin / "emucap"
    with tempfile.TemporaryDirectory() as d, campaign_stream.compare(cli) as verify:
        root = Path(d)
        exe, fw, loop, handler = fixture(root, a.masked)
        image = exe.read_bytes()
        bios = next(fw.glob("*.bin")).read_bytes()
        arms = []
        for arm, width in enumerate(a.windows, 1):
            own = root / f"cold-{arm}"
            own.mkdir()
            env = host_environment(
                a.binary,
                EMUCAP_REPO_ROOT=str(a.repo),
                EMUCAP_PORT=str(free_port()),
                EMUCAP_EMU_HOME=str(own / "home"),
                EMUCAP_MEDNAFEN_FIRMWARE=str(fw),
            )
            w = Witness(own, env, a.bin / "emucap-mcp")
            launch = None
            try:
                w.process.initialize()
                launch = w.launch_frozen("psx", exe)
                verify_launch(launch, a.binary)
                campaign_stream.begin(verify, "reset_release", 0, a.frames)
                irq = rfe = 0
                irq_frames = set()
                peak = 0
                first = entry = None
                started = monotonic()
                for n, start in enumerate(range(0, a.frames, width), 1):
                    end = min(a.frames, start + width)
                    ref = archive.capture(
                        w,
                        own,
                        "next_frame_boundary" if start else "reset_release",
                        end - start,
                    )
                    bundle = Path(ref["bundle_path"])
                    peak = max(
                        peak,
                        sum(p.stat().st_size for p in bundle.rglob("*") if p.is_file()),
                    )
                    for e in archive.event_stream([ref]):
                        p = e["payload"]
                        if e["class"] == archive.CPU and ENTRY <= p["pc"] < loop + 20:
                            assert (
                                p["opcode"]
                                == struct.unpack_from(
                                    "<I", image, 0x800 + p["pc"] - ENTRY
                                )[0]
                            )
                            if entry is None:
                                assert p["pc"] == ENTRY
                                entry = [p["ordinal"], e["clock"]["tick"]]
                        if (
                            e["class"] == archive.CPU
                            and VECTOR <= p["pc"] < VECTOR + 4 * handler
                        ):
                            assert (
                                p["opcode"]
                                == struct.unpack_from("<I", bios, p["pc"] - cop.BASE)[0]
                            )
                        if first is None and e["class"] == archive.CPU:
                            first = [
                                p["ordinal"],
                                p["pc"],
                                p["opcode"],
                                e["clock"]["tick"],
                            ]
                            assert first == [
                                0,
                                cop.BASE,
                                struct.unpack_from("<I", bios)[0],
                                0,
                            ]
                        if e["class"] != archive.EVENT:
                            continue
                        if p["kind"] == 1:
                            irq += 1
                            irq_frames.add(e["frame"])
                            assert (
                                p["handler"] == VECTOR
                                and p["cause"] & 0x400
                                and p["sr_before"] & 0x401 == 0x401
                            )
                        else:
                            assert (
                                p["kind"] == 3 and p["pc"] == VECTOR + (handler - 1) * 4
                            )
                            rfe += 1
                    campaign_stream.release_window(verify, ref, own, arm, n, end)
                guest = ram(w, RAM, 7)
                assert entry is not None
                assert guest[0] == 0x51F0 and irq == rfe == guest[1]
                if a.masked:
                    assert irq == 0
                else:
                    assert a.frames - 1 <= len(irq_frames) == irq <= a.frames, (
                        a.frames,
                        irq,
                    )
                    assert (
                        guest[2] & guest[3] & 1
                        and guest[4] & 0x400
                        and guest[5] & 0x3F == 4
                    )
                    assert loop <= guest[6] <= loop + 20, (hex(loop), hex(guest[6]))
                table = [ram(w, OT_END, 1)[0], *ram(w, OT_END - 4 * (WORDS - 1), 2)]
                assert table == [OT_END - 4, 0xFFFFFF, OT_END - 4 * (WORDS - 1)], table
                arms.append(
                    dict(
                        first=first,
                        exe_entry=entry,
                        guest=guest,
                        services=irq,
                        returns=rfe,
                        fields_with_irq=len(irq_frames),
                        otc=table,
                        peak_bytes=peak,
                        elapsed_s=monotonic() - started,
                    )
                )
            finally:
                try:
                    if launch:
                        w.call("stop", dict(launch_id=launch["launch_id"]))
                finally:
                    w.process.close()
        proof = campaign_stream.finish(verify)
        return dict(
            arms=arms,
            comparison=proof,
            exe_sha256=file_digest(exe),
            bios_sha256=file_digest(next(fw.glob("*.bin"))),
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("bin", "repo", "output"):
        p.add_argument("--" + name, type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--frames", type=int, default=8)
    p.add_argument("--windows", nargs=2, type=int, default=(2, 4))
    p.add_argument("--masked", action="store_true")
    a = p.parse_args()
    a.output.write_text(json.dumps(run(a), indent=2) + "\n")
