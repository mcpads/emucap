"""Assemble an original SH-2 firmware for master VBlank and slave input capture."""

from pathlib import Path
import struct

ENTRY, MASTER, SLAVE = 0x200, 0x300, 0x400
MASTER_IRQ, SLAVE_IRQ = 0x500, 0x580
RAM = 0x06001000


class Code:
    def __init__(self, rom, offset):
        self.rom, self.pc, self.literals = rom, offset, []

    def emit(self, *words):
        for word in words:
            struct.pack_into(">H", self.rom, self.pc, word)
            self.pc += 2

    def load(self, reg, value):
        self.literals.append((self.pc, reg, value))
        self.emit(0)

    def store(self, address, value, size):
        self.load(1, address)
        self.load(0, value)
        self.emit(0x2100 | {1: 0, 2: 1, 4: 2}[size])

    def finish(self):
        self.pc = (self.pc + 3) & ~3
        for ins, reg, value in self.literals:
            disp = (self.pc - ((ins + 4) & ~3)) // 4
            assert 0 <= disp <= 255
            struct.pack_into(">H", self.rom, ins, 0xD000 | reg << 8 | disp)
            struct.pack_into(">I", self.rom, self.pc, value)
            self.pc += 4


def build(directory: Path, masked=False):
    rom = bytearray(512 * 1024)
    for n, ptr in [
        (0, ENTRY),
        (1, 0x060FF000),
        (2, ENTRY),
        (3, 0x060FF000),
        (0x40, MASTER_IRQ),
        (0x47, MASTER_IRQ),
        (0x60, SLAVE_IRQ),
    ]:
        struct.pack_into(">I", rom, 4 * n, ptr)
    c = Code(rom, ENTRY)
    c.load(1, 0xFFFFFFE0)  # BCR1 MD5 pin identifies master or slave.
    c.emit(0x6011, 0x4011, 0x8902)  # MOV.W @r1,r0 ; CMP/PZ r0 ; BT master jump
    c.load(2, SLAVE)
    c.emit(0x422B, 0x0009)
    c.load(2, MASTER)
    c.emit(0x422B, 0x0009)
    c.finish()
    c = Code(rom, MASTER)
    c.load(15, 0x060FF000)
    c.store(RAM, 0, 4)
    c.store(RAM + 4, 0, 4)
    c.store(0xFFFFFEE0, 1, 2)  # ICR.VECMD requests the SCU vector and acknowledges it.
    c.store(0x05FE00A0, 0xBFFF if masked else 0xBFFE, 4)
    c.store(0x0010001F, 2, 1)  # SMPC COMREG: SSHON.
    c.emit(0xE000, 0x400E)  # SR=0.
    m_sleep = c.pc
    c.emit(0x001B, 0xAFFD, 0x0009)  # SLEEP; BRA SLEEP; NOP.
    c.finish()
    c = Code(rom, SLAVE)
    c.load(15, 0x060FE000)
    c.store(0xFFFFFE60, 0x0F00, 2)  # IPRB.FRT=15
    c.store(0xFFFFFE66, 0x6000, 2)  # VCRC input capture vector 0x60
    c.store(0xFFFFFE10, 0x80, 1)  # TIER input capture
    c.emit(0xE070, 0x400E)  # SR.I=7 masks slave V/HBlank IRL while admitting FRT.
    s_sleep = c.pc
    c.emit(0x001B, 0xAFFD, 0x0009)
    c.finish()
    c = Code(rom, MASTER_IRQ)
    c.load(1, RAM)
    c.emit(0x6012, 0x7001, 0x2102)  # Counter in guest RAM.
    c.load(1, 0x01000000)
    c.emit(0x2101)  # A 16-bit write triggers the slave FTI edge.
    # The SCU vector fetch masks interrupts. Re-enable VBlank for the next edge.
    c.store(0x05FE00A0, 0xBFFE, 4)
    c.emit(0x002B, 0x0009)  # RTE; delay-slot NOP.
    c.finish()
    c = Code(rom, SLAVE_IRQ)
    c.load(1, 0xFFFFFE11)
    c.emit(0x6010, 0xE000, 0x2100)  # Read FTCSR before clearing the latched ICF.
    c.load(1, RAM + 4)
    c.emit(0x6012, 0x7001, 0x2102, 0x002B, 0x0009)
    c.finish()
    firmware = directory / "saturn-vdp-sh2.bin"
    firmware.write_bytes(rom)
    (directory / "field.bin").write_bytes(bytes(300 * 2048))
    cue = directory / "field.cue"
    cue.write_text(
        'FILE "field.bin" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n'
    )
    return firmware, cue, m_sleep, s_sleep
