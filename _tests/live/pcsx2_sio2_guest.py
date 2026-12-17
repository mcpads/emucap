"""Generate an EE ELF that writes real SIO2 commands and copies the reply FIFO to RAM."""

import struct
from pathlib import Path

ENTRY = 0x100000
LOOP = 0x81FC0
RESULTS = 0x100200


def fixture(path: Path):
    # t0 = iteration, t1 = poll index, s0 = physical IOP MMIO base.
    init = [
        0x3C101F80,
        0x36108000,
        0x3C112010,
        0x36310200,
        0x24080000,
        0x24090000,
        0x24120001,
        0xAE320008,
        0x08000000 | (LOOP >> 2),
        0,
    ]
    # Decimate the event-yielding loop. Keep 256 eight-byte replies in guest RAM,
    # with the absolute count at RESULTS and the ring at RESULTS + 0x100.
    loop = []
    loop += [
        0xAE28000C,
        0x240A0500,
        0xAE0A0200,
        0xAE2A0010,
        0x240B0001,
        0xA20B0260,
        0x240B0042,
        0xA20B0260,
        0xA2000260,
        0xA2000260,
        0xA2000260,
    ]
    loop += [0x312A00FF, (10 << 16) | (10 << 11) | (3 << 6), 0x01515021]
    for offset in range(5):
        loop += [0x920B0264, 0xA14B0100 + offset]
    loop += [0x25290001, 0xAE290000]
    loop += [0x08000000 | (LOOP >> 2), 0]
    # Keep the reserved EENULL trampoline inside its original 32 bytes.
    # Following kernel code remains live while the BIOS launches the ELF.
    trampoline = [
        0x25080001,
        0x310A00FF,
        0x1540FFFD,
        0,
        0x08000000 | ((ENTRY + 0x100) >> 2),
        0,
    ]
    init += [0] * (0x100 // 4 - len(init)) + loop
    segments = [(ENTRY, init + [0] * (0xC00 // 4 - len(init))), (LOOP, trampoline)]
    ident = b"\x7fELF\x01\x01\x01" + bytes(9)
    buf = bytearray(
        struct.pack(
            "<16sHHIIIIIHHHHHH",
            ident,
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
    )
    for i, (pc, code) in enumerate(segments, 1):
        buf.extend(
            struct.pack("<8I", 1, i * 4096, pc, pc, len(code) * 4, len(code) * 4, 7, 16)
        )
    for i, (_, code) in enumerate(segments, 1):
        buf.extend(bytes(i * 4096 - len(buf)))
        buf.extend(struct.pack(f"<{len(code)}I", *code))
    path.write_bytes(buf)
