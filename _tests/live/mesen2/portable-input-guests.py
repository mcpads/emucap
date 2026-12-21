"""Generated guest programs and readout checks for portable Mesen controller archives."""
import importlib
import struct

PROFILES = {
    "nes": ("nes_rp2a03_dispatch", "nes_controller_latch", "nesMemory", 0x10, [0x4016, 0x4016]),
    "gba": ("gba_arm7tdmi_dispatch", "gba_keyinput", "gbaMemory", 0x02000010, [0x130, 0x131]),
    "gg": ("sms_z80_dispatch", "gg_controller", "smsMemory", 0xc010, [0, 0xc0, 0xdc]),
    "sms": ("sms_z80_dispatch", "sms_controller", "smsMemory", 0xc010, [0xc2, 0xde, 0xdc]),
}


def fixture(system, path, header):
    cart = importlib.import_module("controller-polls").cartridge
    if system == "nes":
        # Enable VBlank NMI, then read all eight serial bits per strobe in its handler.
        body = bytearray(0x100)
        reset = bytes.fromhex("78 d8 a2ff 9a a980 8d0020 4c0a80")
        body[:len(reset)] = reset
        for destination in (0x10, 0x11):
            body.extend(bytes.fromhex("a9018d1640 a9008d1640 a208 ad1640 4a 66"))
            body.extend(bytes([destination, 0xca, 0xd0, 0xf7]))  # ROR zp; DEX; BNE read
        body.append(0x40)  # RTI
        cart("nes", path, None, body)
        rom = bytearray(path.read_bytes())
        rom[16+0x7ffa:16+0x7ffc] = (0x8100).to_bytes(2, "little")
        path.write_bytes(rom)
        return
    cart(system, path, header)
    rom = bytearray(path.read_bytes())
    if system == "gba":
        # ARM7: wait for VCOUNT >= 100, LDRH KEYINPUT, retain both bytes, wait for wrap.
        words = [
            0xe59f002c, 0xe59f102c, 0xe59f202c,  # r0=VCOUNT, r1=KEYINPUT, r2=EWRAM
            0xe1d030b0, 0xe3530064, 0x3afffffc,  # r3=*VCOUNT; BLO
            0xe1d140b0, 0xe1c240b0,              # LDRH r4,[r1]; STRH r4,[r2]
            0xe1d030b0, 0xe3530064, 0x2afffffc,  # wait until VCOUNT < 100
            0xeafffff6, 0xe1a00000,
            0x04000006, 0x04000130, 0x02000010,
        ]
        struct.pack_into("<I", rom, 0, 0xea00002e)
        struct.pack_into("<16I", rom, 0xc0, *words)
    else:
        # Z80: wait for V counter >= 100, read all three ports, then wait for wrap.
        wait = bytes.fromhex("db7e fe64 38fa")
        leave = bytes.fromhex("db7e fe64 30fa")
        reads = b"".join(bytes([0xdb, port, 0x32, 0x10+i, 0xc0])
                         for i, port in enumerate(PROFILES[system][-1]))
        body = wait + reads + leave
        code = bytes([0xf3]) + body + bytes([0x18, (-len(body)-2) & 255])
        rom[:len(code)] = code
        rom[0x7ffa:0x7ffc] = (sum(rom[:0x7ff0]) & 0xffff).to_bytes(2, "little")
    path.write_bytes(rom)


def verify_reads(system, path, events, receipt, words):
    cpu_class, base, _, _, selectors = PROFILES[system]
    data = path.read_bytes()
    previous = None
    pending = []
    seen = []
    for row in events:
        p = row["payload"]
        if row["class"] == (base + ("_with_cpu" if system == "nes" else "_read_with_cpu")):
            assert previous
            pc = previous["pc"]
            if system == "nes":
                assert p["selector"] == 0x4016 and p["main_cpu_boundary_count"] == p["next_cpu_ordinal"]
            elif system == "gba":
                assert previous["opcode"] == int.from_bytes(data[pc-0x08000000:pc-0x08000000+4], "little") == 0xe1d140b0
            else:
                assert previous["opcode_prefix"] == 0xdb and data[pc:pc+2] == bytes([0xdb,p["selector"]])
            pending.append(p)
        elif row["class"] == cpu_class:
            previous = p
            if pending:
                observed = [e["applied_word"] for e in pending]
                if system == "nes":
                    assert len(pending) == 1 and pending[0]["replay_mask"] == 255
                elif system == "gba":
                    assert [e["selector"] for e in pending] == [0x130,0x131]
                    assert p["r4"] == int.from_bytes(bytes(observed), "little") and p["opcode"] == 0xe1c240b0
                else:
                    assert len(pending) == 1 and p["a"] == observed[0] and p["opcode_prefix"] == 0x32
                for e in pending:
                    assert p["ordinal"] + receipt["first_cpu_ordinal"] == e["next_cpu_ordinal"]
                    seen.append((e["selector"],e["applied_word"]))
                pending.clear()
    assert not pending and seen == list(zip(selectors, words)), seen
