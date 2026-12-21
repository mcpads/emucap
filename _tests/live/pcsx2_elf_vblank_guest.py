"""Make an EE ELF which counts VBlank-start interrupt deliveries and returns."""

import struct

ENTRY = 0x100000
WAIT = 0x81FC0
VECTOR = 0x80000200


def ins(op, s, t, imm):
    return op << 26 | s << 21 | t << 16 | (imm & 65535)


def image(path):
    # Park on the core's recognized BIOS wait-loop address. The IRQ handler
    # releases the foreground condition, which proves ERET went back into guest code.
    # r8=kernel vector, r9=counters, r10=INTC base.
    handler = [
        ins(35, 10, 13, 0),
        ins(43, 9, 13, 8),
        ins(13, 0, 13, 4),
        ins(43, 10, 13, 0),
        ins(35, 10, 13, 0),
        ins(43, 9, 13, 12),
        ins(35, 9, 14, 0),
        ins(9, 14, 14, 1),
        ins(43, 9, 14, 0),
        ins(13, 0, 16, 1),
        0x42000018,
        0,
    ]
    code = [
        ins(15, 0, 13, 0x7000),
        0x408D6000,
        ins(15, 0, 8, 0x8000),
        ins(15, 0, 9, 0x0030),
        ins(15, 0, 10, 0x1001),
        ins(9, 10, 10, -0x1000),
    ]
    for i, word in enumerate(handler):
        code += [
            ins(15, 0, 13, word >> 16),
            ins(13, 13, 13, word),
            ins(43, 8, 13, 0x200 + 4 * i),
        ]
    code += [
        ins(43, 9, 0, 0),
        ins(43, 9, 0, 4),
        ins(35, 10, 13, 0x10),
        ins(14, 13, 13, 4),
        ins(43, 10, 13, 0x10),
        ins(13, 0, 13, 4),
        ins(43, 10, 13, 0),
        ins(13, 0, 16, 0),
        ins(15, 0, 13, 0x7001),
        ins(13, 13, 13, 0x401),
        0x408D6000,
        0x08000000 | WAIT >> 2,
        0,
    ]
    loop = [
        ins(4, 16, 0, -1),
        0,
        ins(13, 0, 16, 0),
        ins(35, 9, 14, 4),
        ins(9, 14, 14, 1),
        ins(43, 9, 14, 4),
        0x08000000 | WAIT >> 2,
        0,
    ]
    raw = bytearray(0x2000 + 4 * len(loop))
    struct.pack_into(
        "<16sHHIIIIIHHHHHH",
        raw,
        0,
        b"\x7fELF\x01\x01\x01" + bytes(9),
        2,
        8,
        1,
        ENTRY,
        52,
        0,
        0x20924001,
        52,
        32,
        2,
        0,
        0,
        0,
    )
    for i, (off, loc, words) in enumerate(
        ((0x1000, ENTRY, code), (0x2000, WAIT, loop))
    ):
        struct.pack_into(
            "<8I",
            raw,
            52 + 32 * i,
            1,
            off,
            loc,
            loc,
            4 * len(words),
            4 * len(words),
            7,
            16,
        )
        struct.pack_into(f"<{len(words)}I", raw, off, *words)
    path.write_bytes(raw)
    return len(handler)
