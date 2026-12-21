"""Program both CPUs' actual DMA controllers in their VBlank IRQ callbacks."""

import struct
import importlib.util
from processor_clock import ROOT, cartridge

spec = importlib.util.spec_from_file_location(
    "native_dispatch", ROOT / "_tests/live/nds/dual-dispatch.py"
)
native_fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native_fixture)


def channels():
    return [
        (0, 0, 4, 0x02010000, 0x02020000, [0x719034AC, 0x28774519, 0x11FED022]),
        (1, 2, 2, 0x02010200, 0x02020200, [0x119A, 0x223B, 0x67D3, 0xBB42]),
    ]


def make(path, enable=True, irq_mode=None):
    programs = []
    for cpu, channel, width, src, dst, values in channels():
        original = native_fixture.interrupt_program(cpu)
        words = list(struct.unpack("<" + "I" * (len(original) // 4), original))
        ret = words.index(0xE12FFF1E)
        if irq_mode:
            assert irq_mode in ("enabled","ie_masked","irq_off","ime_off","disabled","coalesced")
            # Read and acknowledge the actual pending mask. Only a VBlank callback
            # programs DMA; the resulting DMA IRQ returns without retriggering it.
            begin = ret - 2
            words[begin] = 0xEA000000 | (len(words) - begin - 2)
            if irq_mode=="coalesced":
                words.extend([0xE5945214,0xE3150001,0x05845214,0x012FFF1E,
                              0xE1A07005,0xE3A05001,0xE5845214])
            else:
                words.extend([0xE5945214,0xE5845214,0xE3150001,0x012FFF1E])
        else:
            words[ret] = 0xEA000000 | (len(words) - ret - 2)
        constants = []

        def load(reg, value):
            constants.append((len(words), value))
            words.append(0xE59F0000 | (reg << 12))

        if irq_mode:
            load(5, 1 if irq_mode=="ie_masked" else 1 | (1 << (8+channel)))
            if irq_mode=="coalesced":
                load(6,1<<(8+channel))
                words.extend([0xE1170006,0x03A05001])
            words.append(0xE5845210)
            if irq_mode=="ime_off":
                words.extend([0xE3A05000,0xE5845208])
        load(4, src)
        for i, value in enumerate(values):
            load(5, value)
            words.append((0xE5845000 + i * 4) if width == 4 else (0xE1C450B0 + i * 2))
        load(5, 0x040000B0 + 12 * channel)
        words.append(0xE5854000)
        load(4, dst)
        words.append(0xE5854004)
        flags = (int(enable) << 31) | ((width == 4) << 26) | len(values)
        if irq_mode and irq_mode!="irq_off":
            flags |= 1 << 30
        if irq_mode=="disabled":
            flags &= ~(1 << 31)
        load(4, flags)
        words.append(0xE5854008)
        if irq_mode=="coalesced":
            words.extend([0xE5954008,0xE3140102,0x1AFFFFFC])
        words.append(0xE12FFF1E)
        for i, value in constants:
            words[i] |= (len(words) - i - 2) * 4
            words.append(value)
        programs.append(struct.pack("<" + "I" * len(words), *words))
    cartridge(path, programs)
