#!/usr/bin/env python3
"""Run a generated SH-4 poller and check the standard Maple reply copied by guest code."""
import argparse
import json
import os
from pathlib import Path
import struct

from instruction_clock import ENTRY, ROOT, Witness, free_port, write_elf

DESCRIPTOR = 0x100
RESPONSE = 0x140
COPY = 0x160


def guest(swapped):
    # R1..R7 hold SB_MDSTAR, descriptor, SB_MDEN, SB_MDST, SB_MMSEL,
    # response and the guest's independent result buffer.
    code = [0] * 7
    code += [0xE001, 0x2302, 0x2502 if not swapped else 0xE000]
    if swapped:
        code += [0x2502]
    code += [0x2122]  # MOV.L R2,@R1
    start = len(code)
    code += [0xE001, 0x2402]  # Start the transfer.
    code += [0x6042, 0x2008, 0x8BFC]  # MOV.L @R4,R0; TST R0,R0; BF poll
    for i in range(4):
        code += [0x5060 | i, 0x1700 | i]  # Copy all four response words.
    code += [0xA000 | ((start - len(code) - 2) & 0xFFF), 0x0009]
    if len(code) % 2:
        code.append(0x0009)
    pool = len(code) * 2
    literals = [0xA05F6C04, (ENTRY & 0x1FFFFFFF) + DESCRIPTOR, 0xA05F6C14,
                0xA05F6C18, 0xA05F6CE8, ENTRY + RESPONSE, ENTRY + COPY]
    for i in range(7):
        displacement = (pool + i * 4 - ((2 * i + 4) & ~3)) // 4
        code[i] = 0xD000 | ((i + 1) << 8) | displacement
    image = bytearray(COPY + 16)
    struct.pack_into(f"<{len(code)}H7I", image, 0, *code, *literals)
    struct.pack_into("<2I", image, DESCRIPTOR, 0x80000001, (ENTRY & 0x1FFFFFFF) + RESPONSE)
    struct.pack_into(">2I" if swapped else "<2I", image, DESCRIPTOR + 8, 0x01002009, 0x01000000)
    return image


def vblank_guest(swapped=False, forged=False, delayed=False, wrong_function=False):
    """Program automatic Maple DMA and copy the response in a guest SH-4 IRQ handler."""
    data = bytearray(0x700)
    # Each segment uses PC-relative MOV.L to load its own literal pool.
    def segment(offset, items):
        ops, literals = [], []
        for item in items:
            if isinstance(item, tuple):
                reg, value = item
                literals.append((len(ops), reg, value))
                ops.append(0)
            else:
                ops.append(item)
        pool = (offset + len(ops) * 2 + 3) & ~3
        for i, (slot, reg, value) in enumerate(literals):
            where = pool + i * 4
            disp = (where - ((offset + 2 * slot + 4) & ~3)) // 4
            ops[slot] = 0xD000 | (reg << 8) | disp
            struct.pack_into("<I", data, where, value)
        struct.pack_into(f"<{len(ops)}H", data, offset, *ops)
    # VBR=ENTRY; IML6NRM=Maple done; MDSTAR=descriptor; MMSEL chosen byte order;
    # automatic DMA and no manual reset latch. SLEEP until an interrupt.
    writes = [(0xA05F6930, 1 << 12), (0xA05F6C04, (ENTRY & 0x1fffffff) + DESCRIPTOR),
              (0xA05F6CE8, int(not swapped)), (0xA05F6C80, 0), (0xA05F6C14, 1),
              (0xA05F6C10, 1)]
    if delayed:
        # Run the hardware-triggered request at line zero, before Flycast parks that VBlank.
        writes += [(0xA05F80CC, 0x0104)]
    ops = [(1,ENTRY),0x412E]  # LDC R1,VBR
    for address, value in writes:
        ops += [(1,address),(2,value),0x2122]
    ops += [(1,0x40000000),0x410E,0x0009 if delayed else 0x001B,0xAFFD,0x0009]
    segment(0, ops)
    struct.pack_into("<2I", data, DESCRIPTOR, 0x80000001, (ENTRY & 0x1fffffff) + RESPONSE)
    struct.pack_into(">2I" if swapped else "<2I", data, DESCRIPTOR+8, 0x01002009,
                     0x02000000 if wrong_function else 0x01000000)
    if forged:
        # Same byte pattern in unrelated RAM has no Maple source.
        data[COPY:COPY+16] = bytes.fromhex("0800230300000001ffff000080808080")
    handler=[(6,ENTRY+RESPONSE),(7,ENTRY+COPY)]
    for i in range(4):
        handler += [0x5060 | i, 0x1700 | i]
    handler += [(1,0xA05F6900),(2,1<<12),0x2122,0x002B,0x0009]
    segment(0x600, handler)
    return data


def run(args, swapped):
    out = args.output / ("word-swapped" if swapped else "little-endian")
    out.mkdir(parents=True)
    media = out / "maple.elf"
    write_elf(media, vblank_guest(swapped) if args.vblank else guest(swapped))
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_REPO_ROOT=str(ROOT))
    for key in ("EMUCAP_EMU_HOME", "FLYCAST_APP", "EMUCAP_FLYCAST_BUILD_HOME", "EMUCAP_FLYCAST_CONFIG"):
        env.pop(key, None)
    w = Witness(out, env, args.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch", dict(system="dc", content_path=str(media), sound=False, display=False,
                                       execution_profile="instruction_recording"))
        w.call("pause")
        revision = w.call("status")["capability_revision"]
        results = []
        for buttons, expected in [([], 0xffff), (["A"], 0xfffb), (["B"], 0xfffd), ([], 0xffff)]:
            w.call("debug", dict(operation="set_input", known_capability_revision=revision,
                                 arguments=dict(port=0, buttons=buttons)))
            assert w.call("step", dict(unit="frames", count=3))["status"] == "completed"
            def read(offset):
                return bytes.fromhex(w.call("read_memory", dict(memory_type="ram",
                    address=(ENTRY & 0xffffff) + offset, length=16))["hex"])
            dma, copy = read(RESPONSE), read(COPY)
            assert dma == copy, (dma.hex(), copy.hex())
            header, function, condition, axes = struct.unpack(">4I" if swapped else "<4I", copy)
            assert header & 0xff == 8 and header >> 24 == 3 and function == 0x01000000, copy.hex()
            assert condition & 0xffff == expected, (buttons, expected, copy.hex())
            results.append(dict(buttons=buttons, guest_response=copy.hex(), axes_word=axes))
        return results
    finally:
        if launch:
            w.call("stop", {"launch_id":launch["launch_id"]})
        w.process.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--vblank", action="store_true")
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    args.output.mkdir(exist_ok=False)
    results = {str(swapped):run(args, swapped) for swapped in (False, True)}
    (args.output / "result.json").write_text(json.dumps(results, indent=2) + "\n")
