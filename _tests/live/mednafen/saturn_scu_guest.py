"""Build an original SH-2 program for sound RAM to high work RAM DMA."""

import struct

import saturn_vdp_guest as sh


def build(
    root,
    *,
    trigger=True,
    cpu_copy=False,
    cache_probe=False,
    level=0,
    partial_write=False,
):
    firmware, cue, _, _ = sh.build(root)
    rom = bytearray(firmware.read_bytes())
    # Only the master branch of the reset dispatcher visits this setup.
    literal = rom.index(sh.MASTER.to_bytes(4, "big"), sh.ENTRY, sh.ENTRY + 0x40)
    struct.pack_into(">I", rom, literal, 0x800)
    c = sh.Code(rom, 0x800)
    for offset, word in enumerate((0xCAFE, 0x5AA5, 0x1122, 0xAABB)):
        c.store(0x25A00100 + 2 * offset, word, 2)

    def cached_sample(slot):
        c.load(1, 0x06001040)
        c.emit(0x6012)
        c.load(2, 0x26000000 + slot)
        c.emit(0x2202)

    if cache_probe:
        c.store(0xFFFFFE92, 0x11, 1)  # CCR.CP + CE
        cached_sample(0x1070)
    for offset, value in [
        (0, 0x05A00100),
        (4, 0x06001040),
        (8, 8),
        (12, 0x102),
        (20, 7),
        (16, 0x101 if trigger else 0x100),
    ]:
        c.store(0x25FE0000 + 0x20 * level + offset, value, 4)
    if cpu_copy:
        c.store(0x26001040, 0xCAFE5AA5, 4)
        c.store(0x26001044, 0x1122AABB, 4)
    if partial_write:
        c.store(0x26001040, 0xDA, 1)  # Uncovered MOV.B replaces the first byte.
    if cache_probe:
        cached_sample(0x1074)
        c.store(0xFFFFFE92, 0x11, 1)
        cached_sample(0x1078)
    c.load(1, 0x26001040)
    c.emit(0x6012)
    c.load(2, 0x06001060)
    c.emit(0x2202)
    c.load(1, sh.MASTER)
    c.emit(0x412B, 0x0009)
    c.finish()

    c = sh.Code(rom, sh.SLAVE_IRQ)
    c.load(1, 0xFFFFFE11)
    c.emit(0x6010, 0xE000, 0x2100)
    c.load(1, 0x27101044)
    c.emit(0x6012)
    c.load(2, 0x06001064)
    c.emit(0x2202, 0x002B, 0x0009)
    c.finish()
    firmware.write_bytes(rom)
    return firmware, cue
