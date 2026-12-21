"""Build a standalone PowerPC program which requests NAP and services VI at 0x500."""

import struct

ENTRY = 0x80003800
RESULT = 0x80006000
VECTOR = 0x80000500


def build(path, wii, mask_vi=False, rearm=False, decrementer=False):
    main = []
    handler = []

    def d(op, rt, ra, imm):
        return (op << 26) | (rt << 21) | (ra << 16) | (imm & 0xFFFF)

    def li(code, r, value):
        code.extend((d(15, r, 0, value >> 16), d(24, r, r, value)))

    def spr(op, r, n):
        return (31 << 26) | (r << 21) | ((n & 31) << 16) | ((n >> 5) << 11) | (op << 1)

    # PI mask permits VI only. The handler stores the actual VI status and
    # interrupted address in separate words before acknowledging the interrupt.
    li(main, 12, 0xCC002000)
    for off, value, op in (
        (2, 0, 44),
        (0x6C, 0, 44),
        (0, 0xF06, 44),
        (0xC, 0x50016, 36),
        (0x10, 0x40017, 36),
        (0x1C, 0x100000, 36),
        (0x24, 0x100000, 36),
        (0x48, 0x1414, 44),
        (0x34, 0, 36),
        (0x38, 0, 36),
        (0x3C, 0, 36),
        (0x30, 0x10080001, 36),
        (2, 5, 44),
    ):
        li(main, 11, value)
        main.append(d(op, 11, 12, off))
    li(main, 3, 0xCC003000)
    li(main, 5, 0 if mask_vi or decrementer else 0x100)
    main.append(d(36, 5, 3, 4))
    li(main, 3, RESULT)
    li(main, 5, 0)
    main.append(d(36, 5, 3, 0))
    main.extend([spr(339, 6, 1008), d(25, 6, 6, 0x40), spr(467, 6, 1008)])  # HID0[NAP]
    # mfmsr; set EE and RI, set POW, mtmsr; isync. The self-branch makes every
    # subsequent ordinary fetch observable if the core does not enter NAP.
    main.extend([0x7CE000A6, d(24, 7, 7, 0x8002), d(25, 7, 7, 4)])
    rearm_pc = ENTRY + len(main) * 4
    if rearm:
        # Keep DEC pending beyond the observation, so only an unmasked VI wakes the CPU.
        li(main, 6, 0x100000 if decrementer else 0x7FFFFFFF)
        main.extend([spr(467, 6, 22), 0x7C0004AC])  # mtdec r6; sync
    main.extend([0x7CE00124, 0x4C00012C])
    wait = ENTRY + len(main) * 4
    main.append(0x48000000 | ((rearm_pc - wait) & 0x03FFFFFC) if rearm else 0x48000000)
    if wii:
        main.append(
            0x7C13FBA6
        )  # SDK HID4 mtspr signature used by Dolphin ELF discovery, unreachable
    li(handler, 8, 0x0C002000)
    li(handler, 9, RESULT & 0x1FFFFFF)
    handler.extend(
        [
            spr(339, 10, 22) if decrementer else d(32, 10, 8, 0x30),
            d(36, 10, 9, 4),
            spr(339, 10, 26),
            d(36, 10, 9, 8),
            d(32, 10, 9, 0),
            d(14, 10, 10, 1),
            d(36, 10, 9, 0),
        ]
    )
    if not decrementer:
        li(handler, 10, 0x10080001)
        handler.append(d(36, 10, 8, 0x30))
    handler.append(0x4C000064)
    vector = 0x80000900 if decrementer else VECTOR
    text, irq = (struct.pack(f">{len(x)}I", *x) for x in [main, handler])
    if wii:
        ident = b"\x7fELF\x01\x02\x01".ljust(16, b"\0")
        header = struct.pack(
            ">16sHHIIIIIHHHHHH", ident, 2, 20, 1, ENTRY, 52, 0, 0, 52, 32, 2, 40, 0, 0
        )

        def seg(off, pc, data):
            return struct.pack(">8I", 1, off, pc, pc, len(data), len(data), 5, 4)

        data = header + seg(256, ENTRY, text) + seg(256 + len(text), vector, irq)
        path.write_bytes(data.ljust(256, b"\0") + text + irq)
    else:
        text += bytes(-len(text) % 32)
        irq += bytes(-len(irq) % 32)
        header = bytearray(256)
        for o, v in [
            (0, 256),
            (4, 256 + len(text)),
            (0x48, ENTRY),
            (0x4C, vector),
            (0x90, len(text)),
            (0x94, len(irq)),
            (0xE0, ENTRY),
        ]:
            struct.pack_into(">I", header, o, v)
        path.write_bytes(header + text + irq)
    return wait, (vector & 0xFFFF) + len(handler) * 4 - 4
