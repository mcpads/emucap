"""Build a GameCube DOL which copies both channel-zero SI responses to a RAM ring."""

import struct

ENTRY = 0x80003100
RING = 0x80004000
SLOTS = 64


def build(path):
    words = []

    def emit(op, rt, ra, imm):
        words.append((op << 26) | (rt << 21) | (ra << 16) | (imm & 0xFFFF))

    # Configure active NTSC VI fields, as in the pacing fixture. Direct HLE boot
    # leaves VI disabled until the guest programs it.
    emit(15, 12, 0, 0xCC00)
    emit(24, 12, 12, 0x2000)
    for offset, value, store in (
        (2, 0, 44),
        (0x6C, 0, 44),
        (0, 0x0F06, 44),
        (0x0C, 0x00050016, 36),
        (0x10, 0x00040017, 36),
        (0x1C, 0x00100000, 36),
        (0x24, 0x00100000, 36),
        (0x48, 0x1414, 44),
        (2, 5, 44),
    ):
        emit(15, 11, 0, value >> 16)
        emit(24, 11, 11, value)
        emit(store, 11, 12, offset)
    emit(15, 3, 0, 0xCC00)  # MMIO channel zero.
    emit(24, 3, 3, 0x6400)
    emit(15, 4, 0, 0x8000)
    emit(24, 4, 4, 0x4000)
    emit(15, 6, 0, 0x4003)  # CMD_DIRECT, analog mode 3.
    emit(15, 7, 0, 3)
    emit(24, 7, 7, 0x0801)  # 3 outbound bytes, 8 inbound, TSTART.
    emit(15, 8, 0, 0x80)
    emit(24, 8, 8, 0x80)  # Periodic poll interval 128 lines, EN0.
    emit(36, 8, 3, 0x30)
    emit(14, 9, 0, 0)
    emit(36, 9, 4, 0)
    emit(14, 10, 4, 16)
    loop = len(words)
    emit(32, 5, 3, 0x38)
    emit(29, 5, 5, 0x2000)  # andis. r5,r5,0x2000 (RDST0)
    words.append(0x41820000 | (((loop - len(words)) * 4) & 0xFFFC))
    for src, dest in ((4, 0), (8, 4)):
        emit(32, 5, 3, src)
        emit(36, 5, 10, dest)
    # Re-reading the latched words does not initiate another SI poll.
    for src in (4, 8):
        emit(32, 5, 3, src)
    emit(36, 6, 3, 0x80)
    emit(36, 7, 3, 0x34)
    for src, dest in ((0x80, 8), (0x84, 12)):
        emit(32, 5, 3, src)
        emit(36, 5, 10, dest)
    emit(14, 9, 9, 1)
    emit(36, 9, 4, 0)  # Publish completed pair count after all four words.
    emit(14, 10, 10, 16)
    emit(28, 9, 5, SLOTS - 1)  # andi. r5,r9,63
    words.append(0x40820000 | (((loop - len(words)) * 4) & 0xFFFC))
    emit(14, 10, 4, 16)
    words.append(0x48000000 | (((loop - len(words)) * 4) & 0x3FFFFFC))
    text = struct.pack(f">{len(words)}I", *words)
    text += bytes(-len(text) % 32)  # DOL apploader reads complete 32-byte cache lines.
    header = bytearray(256)
    for offset, value in [(0, 256), (0x48, ENTRY), (0x90, len(text)), (0xE0, ENTRY)]:
        struct.pack_into(">I", header, offset, value)
    path.write_bytes(header + text)
