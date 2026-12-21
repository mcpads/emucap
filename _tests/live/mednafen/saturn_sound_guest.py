"""Original SH-2 firmware which installs a small SCSP sound-RAM 68000 program."""

import struct

import saturn_vdp_guest as sh

SOUND_PC = 0x100
SOUND_SSP = 0x7FF00
OPCODES = [(0x100, 0x7007), (0x102, 0x5280), (0x104, 0x23C0), (0x10A, 0x4E72)]


def build(root, enabled, busy=False):
    fw, cue, _, _ = sh.build(root)
    rom = bytearray(fw.read_bytes())
    struct.pack_into(">I", rom, 0, 0x800)
    struct.pack_into(">I", rom, 8, 0x800)
    c = sh.Code(rom, 0x800)
    for off, word in [
        (0, SOUND_SSP >> 16),
        (2, SOUND_SSP & 0xFFFF),
        (4, 0),
        (6, SOUND_PC),
    ]:
        c.store(0x25A00000 + off, word, 2)
    words = [0x7007, 0x5280, 0x23C0, 0, 0x0200, 0x4E72, 0x2700]
    if busy:
        # MOVEQ #0,D0; MOVE.W #299,D1; ADDQ.L #1,D0; DBF D1,ADDQ
        words = [0x7000, 0x323C, 299, 0x5280, 0x51C9, 0xFFFC, *words[2:]]
    for i, word in enumerate(words):
        c.store(0x25A00100 + i * 2, word, 2)
    c.store(0x25A00200, 0, 2)
    c.store(0x25A00202, 0, 2)
    c.store(0xFFFFFEE0, 1, 2)
    c.store(0x05FE00A0, 0xBFFE, 4)
    c.store(0x0010001F, 6 if enabled else 7, 1)
    c.emit(0xE000, 0x400E, 0x001B, 0xAFFD, 0x0009)
    c.finish()
    c = sh.Code(rom, sh.MASTER_IRQ)
    c.load(1, 0x25A00200)
    c.emit(0x6012)
    c.load(2, 0x26001060)
    c.emit(0x2202)
    c.store(0x05FE00A0, 0xBFFE, 4)
    c.emit(0x002B, 0x0009)
    c.finish()
    fw.write_bytes(rom)
    return fw, cue
