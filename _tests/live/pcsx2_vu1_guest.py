"""Upload two alternating VU1 microprogram variants through the real VIF1 FIFO."""

from pcsx2_elf_vblank_guest import ins
from pcsx2_vu0_guest import EE_ENTRY, EE_RESULT, PAIRS, SENTINEL, write_elf

MICRO_ENTRY = 0x27F
PACKET = EE_ENTRY + 0x400


def fixture(path):
    code = []

    def imm(r, value):
        code.extend((ins(15, 0, r, value >> 16), ins(13, r, r, value)))

    imm(8, 0x70000000)
    code.append(0x40886000)
    imm(8, 0xB0005000)  # VIF1 FIFO
    imm(9, 0xB100C000)  # VU1 DMEM
    imm(11, EE_RESULT)
    imm(10, SENTINEL)
    code.append(ins(43, 9, 10, 32))
    imm(12, PACKET)
    loop = EE_ENTRY + 4 * len(code)

    def wait_run():
        imm(10, 0x100)
        code.extend((ins(9, 10, 10, -1), ins(7, 10, 0, -2), 0))

    packets = []
    for variant in (0x123, 0x234):
        pairs = [((PAIRS[0][0] & ~0x7FF) | variant, PAIRS[0][1]), *PAIRS[1:]]
        words = [(0x4A << 24) | len(pairs) << 16 | MICRO_ENTRY]
        words.extend(word for pair in pairs for word in pair)
        words.append(0x15000000 | MICRO_ENTRY)  # MSCALF releases the queued program
        words.extend([0] * (-len(words) % 4))
        for n in range(0, len(words), 4):
            code.extend(
                (ins(0x1E, 12, 13, 4 * (len(packets) + n)), ins(0x1F, 8, 13, 0))
            )
        packets.extend(words)
        wait_run()
        for n in range(3):
            code.extend(
                (
                    ins(35, 9, 10, n * 16),
                    ins(43, 11, 10, n * 4 + (0 if variant == 0x123 else 16)),
                )
            )
    # Replace only the lower word by EE MMIO and start from EE CTC2 CMSAR1.
    # The most recent VIF1 transfer remains 0x234 but actual decode uses 0x345.
    imm(14, 0xB1008000 + MICRO_ENTRY * 8)
    imm(10, (PAIRS[0][0] & ~0x7FF) | 0x345)
    code.append(ins(43, 14, 10, 0))
    imm(10, MICRO_ENTRY)
    code.append(0x48C00000 | 10 << 16 | 31 << 11)
    wait_run()
    for n in range(3):
        code.extend((ins(35, 9, 10, n * 16), ins(43, 11, 10, n * 4 + 32)))
    code.extend((ins(35, 11, 10, 12), ins(9, 10, 10, 1), ins(43, 11, 10, 12)))
    imm(10, 0x8000)
    code.extend((ins(9, 10, 10, -1), ins(7, 10, 0, -2), 0, 0x08000000 | loop >> 2, 0))
    assert EE_ENTRY + len(code) * 4 <= PACKET
    write_elf(path, code + [0] * ((PACKET - EE_ENTRY) // 4 - len(code)) + packets)
