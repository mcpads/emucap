"""A PS2 EE ELF that runs a VU0 microprogram and copies guest DMEM back to EE RAM."""

import struct
from pcsx2_elf_vblank_guest import ins

EE_ENTRY = 0x100000
EE_RESULT = 0x300000
UPPER_NOP = 0x2FF
ISW_X = 5 << 25 | 1 << 24
IADDIU = 8 << 25
PAIRS = [
    (IADDIU | 1 << 16 | 0x123, UPPER_NOP),
    (ISW_X | 1 << 16, UPPER_NOP),
    (0x3F800000, UPPER_NOP | 1 << 31),
    (0x01E10000, 0x01E00040),  # LQ vf1 and upper ADDx targeting vf1: lower discarded
    (0x8000033C, 0x01E00880),  # dependent upper ADDx vf2,vf1,vf0.x
    (0x81E003BC, UPPER_NOP),  # DIV Q,vf0.w,vf0.w
    (0x800003BF, UPPER_NOP),  # WAITQ, dependency on the FDIV pipeline
    (IADDIU | 2 << 16 | 1 << 11 | 1, UPPER_NOP | 1 << 30),
    (ISW_X | 2 << 16 | 1, UPPER_NOP),
    (ISW_X | 2 << 16 | 2, UPPER_NOP),  # beyond the E delay
]
SENTINEL = 0x87654321


def fixture(path):
    words = []

    def imm(reg, value):
        words.extend((ins(15, 0, reg, value >> 16), ins(13, reg, reg, value)))

    imm(8, 0x70000000)
    words.append(0x40886000)  # COP0 Status: kernel mode, COP2 enabled
    imm(8, 0xB1000000)  # uncached VU0 micro memory
    imm(9, 0xB1004000)  # uncached VU0 data memory
    imm(11, EE_RESULT)
    for i, pair in enumerate(PAIRS):
        for j, w in enumerate(pair):
            imm(10, w)
            words.append(ins(43, 8, 10, i * 8 + 4 * j))
    imm(10, SENTINEL)
    words.append(ins(43, 9, 10, 32))
    # EE COP2 macro arithmetic has no VU0 micro-PC or microprogram pair.
    imm(12, 0x1A)
    words.extend((0x48CC2000, 0x4A0420F0, 0x484C1800, ins(43, 11, 12, 16)))
    loop = EE_ENTRY + 4 * len(words)
    words.append(0x4A000038)  # VCALLMS 0
    for n in range(3):
        words.extend((ins(35, 9, 10, 16 * n), ins(43, 11, 10, 4 * n)))
    words.extend((ins(35, 11, 10, 12), ins(9, 10, 10, 1), ins(43, 11, 10, 12)))
    imm(10, 0x8000)
    words.extend((ins(9, 10, 10, -1), ins(7, 10, 0, -2), 0, 0x08000000 | loop >> 2, 0))
    write_elf(path, words)


def write_elf(path, words):
    raw = bytearray(0x1000 + 4 * len(words))
    struct.pack_into(
        "<16sHHIIIIIHHHHHH",
        raw,
        0,
        b"\x7fELF\x01\x01\x01" + bytes(9),
        2,
        8,
        1,
        EE_ENTRY,
        52,
        0,
        0x20924001,
        52,
        32,
        1,
        0,
        0,
        0,
    )
    struct.pack_into(
        "<8I",
        raw,
        52,
        1,
        0x1000,
        EE_ENTRY,
        EE_ENTRY,
        len(words) * 4,
        len(words) * 4,
        7,
        16,
    )
    struct.pack_into(f"<{len(words)}I", raw, 0x1000, *words)
    path.write_bytes(raw)
