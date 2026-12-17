"""Send an EE DMA packet to IOP RAM. The IOP IRQ handler reads and acknowledges its payload."""

from pcsx2_elf_vblank_guest import ins
from pcsx2_vu0_guest import write_elf, EE_ENTRY, EE_RESULT

IOP_HANDLER = 0x801D0000
IOP_BUFFER = 0x1D0200
EE_PACKET = 0x00301000
EE_MMIO = 0xB000C400


def fixture(path, *, return_dma=False, delay=None):
    words = []

    def imm(r, v):
        words.extend((ins(15, 0, r, v >> 16), ins(13, r, r, v)))

    def store(base, offset, v):
        imm(10, v)
        words.append(ins(43, base, 10, offset))

    # Only k0 and k1 are used by the IOP handler.
    handler = [
        ins(15, 0, 26, 0x1F80),
        ins(43, 26, 0, 0x1070),
        ins(15, 0, 27, 0x0100),
        ins(43, 26, 27, 0x1538),  # start DMA10
        ins(15, 0, 26, 0x801D),
        ins(35, 26, 27, 0x200),
        0,
        ins(43, 26, 27, 0x104),
        ins(35, 26, 27, 0x204),
        0,
        ins(43, 26, 27, 0x108),
        ins(35, 26, 27, 0x100),
        0,
        ins(9, 27, 27, 1),
        ins(43, 26, 27, 0x100),
        0x401A7000,
        0,
        26 << 21 | 8,
        0x42000010,
    ]
    if return_dma:
        # Save incoming t0, submit an IOP→EE packet once per new payload, then restore t0.
        ack = [
            ins(43, 26, 8, 0x114),
            ins(35, 26, 27, 0x200),
            ins(35, 26, 8, 0x110),
            0,
            ins(4, 27, 8, 9),
            0,
            ins(43, 26, 27, 0x110),
            ins(15, 0, 26, 0x1F80),
            ins(15, 0, 27, 0x1D),
            ins(13, 27, 27, 0x300),
            ins(43, 26, 27, 0x152C),
            ins(15, 0, 27, 0x0100),
            ins(43, 26, 27, 0x1528),
            ins(15, 0, 26, 0x801D),
            ins(35, 26, 8, 0x114),
            0,
        ]
        handler[-4:-4] = ack
    imm(10, 0x70000000)
    words.append(0x408A6000)
    imm(8, 0xBC1D0000)
    imm(9, 0xBC000000)
    imm(11, EE_RESULT)
    imm(12, 0xA0000000 | EE_PACKET)
    imm(13, EE_MMIO)
    for i, w in enumerate(handler):
        store(8, 4 * i, w)
    for ofs in (0x100, 0x104, 0x108, 0x200, 0x204):
        words.append(ins(43, 8, 0, ofs))
    if return_dma:
        for ofs in (0x110, 0x114):
            words.append(ins(43, 8, 0, ofs))
        for i, v in enumerate([0x801D0200, 3, 0x70000001, 0x302000, 0, 0]):
            store(8, 0x300 + 4 * i, v)
        imm(14, 0xB000C000)
        imm(15, 0xA0302000)
    store(9, 0x84, 0)
    store(9, 0x80, 0x08000000 | ((IOP_HANDLER >> 2) & 0x3FFFFFF))
    for i, v in enumerate(
        [0x80000000 | IOP_BUFFER, 4, 0, 0, 0, 0x592E1681, 0x87FEDCBA, 0xF1256700]
    ):
        store(12, i * 4, v)
    imm(16, 0x51F10000)
    loop = EE_ENTRY + 4 * len(words)
    words.extend((ins(9, 16, 16, 1), ins(43, 12, 16, 16)))
    if return_dma:
        store(14, 32, 0)
        store(14, 0, 0x104)
    store(13, 16, EE_PACKET)
    store(13, 32, 2)
    store(13, 0, 0x101)
    words.extend((ins(35, 8, 10, 0x104), ins(5, 10, 16, -2), 0))
    for i, ofs in enumerate((0x100, 0x104, 0x108, 0x200, 0x204)):
        words.extend((ins(35, 8, 10, ofs), ins(43, 11, 10, i * 4)))
    if return_dma:
        words.extend((ins(35, 15, 10, 0), ins(5, 10, 16, -2), 0))
        for i in range(4):
            words.extend((ins(35, 15, 10, 4 * i), ins(43, 11, 10, 20 + 4 * i)))
    imm(10, delay if delay is not None else (0x80000 if return_dma else 0x30000))
    words.extend((ins(9, 10, 10, -1), ins(7, 10, 0, -2), 0, 0x08000000 | loop >> 2, 0))
    write_elf(path, words)
