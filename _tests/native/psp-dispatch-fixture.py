"""Generate a small Allegrex branch/annul/VFPU/VBlank program in the pinned PRX loader shell."""
import argparse
import struct
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--source", required=True, type=Path, help="pinned PPSSPP source checkout")
parser.add_argument("--output", required=True, type=Path)
program = parser.add_mutually_exclusive_group()
program.add_argument("--controller", choices=("vblank", "timer"), help="peek and read controller samples into guest RAM")
program.add_argument("--rtc", action="store_true", help="read guest UTC, local and kernel libc clocks")
program.add_argument("--renderer", action="store_true", help="render a moving depth occluder and masked foreground")
program.add_argument("--self-texture", action="store_true", help="cache a render target across guest TEXFLUSH")
args = parser.parse_args()
data = bytearray((args.source / "pspautotests/demos/displayWait.prx").read_bytes())
u32 = lambda off: struct.unpack_from("<I", data, off)[0]
shoff, entry = u32(32), u32(24)
text_off = u32(shoff + 40 + 16)
stub = u32(shoff + 13 * 40 + 16)
name, _, counts, nids, stubs = struct.unpack_from("<5I", data, stub)
assert data[text_off+name:text_off+name+11] == b"sceDisplay\0"
assert u32(text_off+nids) == 0x40F1469C  # sceDisplayWaitVblankStartMulti
assert entry == 0xAC and counts >> 16 == 6
words = [
    0x3C083F80,  # lui t0,0x3f80
    0x48E80015,  # mtv t0,S[21]
    0x48690015,  # mfv t1,S[21]
    0x51000001,  # beql t0,zero,+1 (not taken, annul next)
    0x340ADEAD,
    0x10000001,  # taken branch, executes increment in delay slot
    0x26100001,  # addiu s0,s0,1
    0x24040001,  # one VBlank
]
call = entry + len(words)*4
words += [0x04110000 | (((stubs-call-4)//4) & 0xffff), 0]  # bal stub
branch = entry + len(words)*4
words += [0x10000000 | (((entry-branch-4)//4) & 0xffff), 0]


def call_import(target):
    pc = entry + len(words) * 4
    words.extend([0x04110000 | (((target - pc - 4) // 4) & 0xffff), 0])


if args.controller:
    # Reuse the six display stubs for sceCtrl, and the GE pair for display waits.
    mod, _, count, display_nids, display_stubs = struct.unpack_from("<5I", data, stub + 20)
    assert data[text_off + mod:text_off + mod + 11] == b"sceGe_user\0" and count >> 16 == 2
    data[text_off + mod:text_off + mod + 11] = b"sceDisplay\0"
    data[text_off + name:text_off + name + 11] = b"sceCtrl".ljust(11, b"\0")
    struct.pack_into("<I", data, text_off + display_nids, 0x40F1469C)
    struct.pack_into("<4I", data, text_off + nids, 0x6A2774F3, 0x3A622550, 0xC152080A, 0x1F803938)
    words = [0x34040000 | (5555 if args.controller == "timer" else 0)]
    call_import(stubs)  # sceCtrlSetSamplingCycle
    # Use the PRX's own .bss. A Slim PSP can put the thread stack above the public main RAM window.
    bss = u32(shoff + 33 * 40 + 12)
    assert bss == 0x8554 and u32(shoff + 33 * 40 + 20) >= 96
    remaining = bss - (entry + len(words) * 4) - 0x7FF0
    words.append(0x27F07FF0)  # addiu s0,ra,0x7ff0
    loop = len(words)
    words.append(0x24040002)  # Two VBlanks leave unread samples in the PSP ring.
    call_import(display_stubs)
    # First instruction after the wait. The test saves here with samples in the ring.
    for offset, buffers, index in [(0, 2, 1), (32, 1, 2), (48, 1, 3), (64, 1, 3)]:
        words.extend([0x26040000 | (remaining + offset), 0x24050000 | buffers])
        call_import(stubs + index * 8)
    words.extend([0x10000000 | ((loop - len(words) - 1) & 0xffff), 0])

if args.renderer or args.self_texture:
    mod, _, count, ge_nids, ge_stubs = struct.unpack_from("<5I", data, stub + 20)
    assert data[text_off + mod:text_off + mod + 11] == b"sceGe_user\0" and count >> 16 == 2
    assert (u32(text_off+nids+4), u32(text_off+nids+8)) == (0x0E20F177, 0x289D82FE)
    struct.pack_into("<2I", data, text_off + ge_nids, 0xAB49E76A, 0xB287BD61)
    extent = (271 << 10) | 479

if args.renderer:
    # Emit an original GE list in unused VRAM. On alternating frames the
    # depth buffer is left untouched. A masked draw must still see the
    # preceding near occluder, even when the next frame follows a load.
    display_list = [
        0x10040000, 0x9C000000, 0x9D040200, 0x9E088000, 0x9F040200, 0xD2000003,
        0x15000000, 0x16000000 | extent, 0xD4000000, 0xD5000000 | extent,
        0xD6000000, 0xD700FFFF, 0x1280011C,  # through, 16-bit positions, RGBA8888
        0x23000000, 0xE7000000, 0xD3000701,  # clear color, stencil, depth
        0x011A0400, 0x04060002, 0xD3000401,  # near occluder changes depth only
        0x011A0418, 0x04060002, 0xD3000000,
        0x23000001, 0xDE000004, 0xE7000001,  # depth less, no depth writes
        0x011A0430, 0x04060002, 0x0F000000, 0x0C000000,
    ]
    vertices = []
    for color, z in [(0xFF100804, 0xFFFF), (0xFF100804, 0x2000), (0xFF802010, 0x8000)]:
        vertices.extend([color, 0, z, color, (272 << 16) | 480, z])
    words = [0x3C10041A, 0x3C11FF80, 0x34120000]  # s0=list, s1=color, s2=frame

    def write_word(offset, value):
        words.extend([0x3C080000 | (value >> 16), 0x35080000 | (value & 65535), 0xAE080000 | offset])

    for i, word in enumerate(display_list):
        write_word(i * 4, word)
    for i, word in enumerate(vertices):
        write_word(0x400 + i * 4, word)
    words.extend([0x34040000, 0x340501E0, 0x34060110])
    call_import(stubs + 8)  # display mode
    loop = len(words)
    words.extend([0x26311109, 0xAE110430, 0xAE11043C, 0xAE120480])  # vary foreground
    words.append(0x32480001)  # andi t0,s2,1
    odd = len(words)
    words.extend([0, 0])
    write_word(15 * 4, 0xD3000701)
    write_word(20 * 4, 0x04060002)
    # The near occluder alternates between 120 and 376 pixels wide.
    words.extend([0x32480002, 0x000849C0, 0x25290078, 0x3C0A0110, 0x012A4825, 0xAE090428])
    done = len(words)
    words.extend([0, 0])
    words[odd] = 0x15000000 | (len(words) - odd - 1)  # bnez t0,retain
    write_word(15 * 4, 0xD3000301)
    write_word(20 * 4, 0x00000000)
    words[done] = 0x10000000 | (len(words) - done - 1)
    words.extend([0x02002021, 0x34050000, 0x2406FFFF, 0x34070000])
    call_import(ge_stubs)
    words.append(0x34040000)
    call_import(ge_stubs + 8)
    words.extend([0x3C040400, 0x34050200, 0x34060003, 0x34070000])
    call_import(stubs + 16)  # set 8888 display, immediate
    words.extend([0x26520001, 0x34040001])
    call_import(stubs)
    words.extend([0x10000000 | ((loop - len(words) - 1) & 0xffff), 0])
    assert entry + len(words) * 4 < 0x6884

if args.self_texture:
    # All four lists draw to one 480x272 target. Self-texturing caches A.
    # Painting B must leave A in the cache until an explicit GE TEXFLUSH.
    setup = [
        0x10040000, 0x9C000000, 0x9D040200, 0x9E088000, 0x9F040200, 0xD2000003,
        0x15000000, 0x16000000 | extent, 0xD4000000, 0xD5000000 | extent,
        0xD6000000, 0xD700FFFF, 0x23000000, 0xE7000000,
    ]

    def paint(va):
        return [0x1E000000, 0x1280011C, 0xD3000701, va, 0x04060002, 0xD3000000]

    def texture(va):
        return [
            0x1E000001, 0x1280011E, 0xA0000000, 0xA8040200, 0xB8000909,
            0xC0000000, 0xC2000000, 0xC3000003, 0xC6000000, 0xC7000101,
            0xC9000103, va, 0x04060002, 0x1E000000,
        ]

    lists = [
        setup + paint(0x011A0400),
        [0xCB000000] + texture(0x011A0500) + paint(0x011A0420),
        texture(0x011A0520),
        [0xCB000000] + texture(0x011A0540),
    ]
    words = [0x3C10041A]

    def write_words(at, values):
        for i, word in enumerate(values):
            words.extend([0x3C080000 | (word >> 16), 0x35080000 | (word & 65535), 0xAE080000 | (at + 4*i)])

    for i, commands in enumerate(lists):
        write_words(i * 256, commands + [0x0F000000, 0x0C000000])
    for i, color in enumerate((0xFF1100CC, 0xFF22BB00)):
        write_words(0x400 + i * 32, [color, 0, 0xFFFF, color, (272 << 16) | 480, 0xFFFF])
    for i, (u, w) in enumerate(((0, 480), (0, 240), (240, 240))):
        write_words(0x500 + i * 32, [u, 0xFFFFFFFF, 0, 0, (272 << 16) | 480,
                                     0xFFFFFFFF, (272 << 16) | w, 0])
    words.extend([0x34040000, 0x340501E0, 0x34060110])
    call_import(stubs + 8)
    origin = len(words)
    words.extend([0] * 6)

    def submit(index):
        words.extend([0x26040000 | (index * 256), 0x34050000, 0x2406FFFF, 0x34070000])
        call_import(ge_stubs)
        words.append(0x34040000)
        call_import(ge_stubs + 8)

    submit(0)
    words.extend([0x3C040400, 0x34050200, 0x34060003, 0x34070000])
    call_import(stubs + 16)
    words.append(0x34040005)
    call_import(stubs)
    for i in range(3):
        submit(1 + i)
        words[origin + 2*i] = 0x27E80000 | (4 * (len(words) - origin))
        words[origin + 2*i+1] = 0xAE080600 | (4 * i)
        words.append(0)
    words.extend([0x34040001])
    call_import(stubs)
    words.extend([0x1000FFFC, 0])
    assert entry + len(words) * 4 < 0x6884

if args.rtc:
    mod, _, count, rtc_nids, rtc_stubs = struct.unpack_from("<5I",data,stub+20)
    assert data[text_off+mod:text_off+mod+11] == b"sceGe_user\0" and count >> 16 == 2
    data[text_off+mod:text_off+mod+11] = b"sceRtc".ljust(11, b"\0")
    struct.pack_into("<II",data,text_off+rtc_nids,0x3f7ad767,0x34885e0d)
    words = [0x27bdffe0,0x03a02021]  # reserve stack and set a0
    call_import(rtc_stubs)  # sceRtcGetCurrentTick(sp)
    words.extend([0x8fb00000,0x8fb10004,0x03a02021,0x27a50008])
    call_import(rtc_stubs+8)  # sceRtcConvertUtcToLocalTime(sp,sp+8)
    user, _, count, util_nids, util_stubs = struct.unpack_from("<5I",data,stub + 8 * 20)
    assert data[text_off+user:text_off+user+13] == b"UtilsForUser\0" and count >> 16 == 1
    struct.pack_into("<I", data, text_off+util_nids, 0x27CC57F0)
    words.extend([0x8fb20008,0x8fb3000c,0x27A40010])  # s0:s1 UTC, s2:s3 local
    call_import(util_stubs)  # sceKernelLibcTime(sp+16)
    words.extend([0x0040A021,0x8FB50010,0x34040001])  # s4 return, s5 stored seconds
    call_import(stubs)
    pc = entry+len(words)*4
    words.extend([0x10000000 | (((entry+4-pc-4)//4)&0xffff),0])
struct.pack_into("<"+"I"*len(words), data, text_off+entry, *words)
# PC-relative test instructions require no relocation. Keep all original PRX records outside it.
relheader = shoff + 2 * 40
base, size = u32(relheader+16), u32(relheader+20)
records = [data[i:i+8] for i in range(base, base+size, 8)
           if not entry <= u32(i) < entry+len(words)*4]
data[base:base+len(records)*8] = b"".join(records)
struct.pack_into("<I", data, relheader+20, len(records)*8)
args.output.write_bytes(data)
