"""Generate cartridges with known switch writes, executable banks and file offsets."""
from pathlib import Path

BANK_SIZE = 0x4000


# Each entry specifies the write address/value and the expected bank/PC of the following CALL.
# The final CALL always targets $4000 in the last selected ROMX bank.
MBC1_WRITES = [(0x2000, 1, 1, 0x4000), (0x2000, 2, 2, 0x4000),
               (0x4000, 1, 0, 0x0200)]
BANK_CASES = {
    "mbc1": (0x01, 64, MBC1_WRITES + [(0x6000, 1, 32, 0x0200)], 34),
    "mbc1m": (0x01, 64, MBC1_WRITES + [(0x6000, 1, 16, 0x0200)], 18),
    "mbc2": (0x05, 16, [(0x2100, 0x1f, 15, 0x4000), (0x2000, 10, 15, 0x4000),
                         (0x2100, 0, 1, 0x4000), (0x2100, 2, 0, 0x0200)], 2),
    "mbc3": (0x11, 128, [(0x2000, 1, 1, 0x4000), (0x2000, 0, 1, 0x4000),
                          (0x2000, 127, 127, 0x4000), (0x2000, 2, 0, 0x0200)], 2),
    "mbc5": (0x19, 512, [(0x2000, 1, 1, 0x4000), (0x2000, 0, 0, 0x4000),
                          (0x3000, 1, 256, 0x4000), (0x2000, 2, 0, 0x0200)], 258),
    "mbc7": (0x22, 128, [(0x2000, 0x80, 0, 0x4000), (0x2000, 0xff, 127, 0x4000),
                          (0x4000, 0x40, 127, 0x4000), (0x2000, 2, 0, 0x0200)], 2),
}


def probes(mapper):
    _, _, steps, last = BANK_CASES[mapper]
    visits = [(0, 0x0200)] + [(bank, pc) for _, _, bank, pc in steps] + [(last, 0x4000)]
    signatures = dict(zip(dict.fromkeys(visits),
                          [(0x06, 0xa0), (0x0e, 0xb1), (0x16, 0xb2), (0x1e, 0xc0), (0x26, 0xc2)]))
    return [(bank, pc, *signatures[(bank, pc)]) for bank, pc in visits]


def build(header_source: Path, destination: Path, mapper):
    logo = header_source.read_bytes()[0x104:0x134]
    if len(logo) != 48 or not any(logo):
        raise ValueError("a bootable Game Boy cartridge header is required")
    cart_type, banks, steps, _ = BANK_CASES[mapper]
    rom = bytearray(banks * BANK_SIZE)
    rom[0x100:0x104] = bytes.fromhex("00 C3 50 01")  # NOP; JP $0150
    rom[0x104:0x134] = logo
    rom[0x134:0x13e] = b"EMUCAP MBC"
    rom[0x143] = 0x80 if destination.suffix == ".gbc" else 0
    rom[0x147:0x14a] = bytes([cart_type, banks.bit_length() - 2, 0])
    if mapper == "mbc1m":
        rom[0x40104:0x40134] = logo  # the second header selects the multicart wiring in Mesen
    program = bytearray.fromhex("f3 cd0002")  # DI; CALL $0200
    for address, value, _, target in steps:
        program.extend(bytes([0x3e, value, 0xea]) + address.to_bytes(2, "little"))
        program.extend(bytes([0xcd]) + target.to_bytes(2, "little"))
    program.extend(bytes.fromhex("cd0040 18fe"))
    # A mode switch can move the running program as well as its CALL target.
    for bank in {bank for _, _, bank, target in steps if target == 0x0200} | {0}:
        start = bank * BANK_SIZE + 0x150
        rom[start:start + len(program)] = program
    for bank, address, opcode, operand in probes(mapper):
        offset = bank * BANK_SIZE + address % BANK_SIZE
        rom[offset:offset+3] = bytes([opcode, operand, 0xc9])
    rom[0x14d] = (-sum(rom[0x134:0x14d]) - 25) & 255
    rom[0x14e:0x150] = (sum(rom) & 65535).to_bytes(2, 'big')
    destination.write_bytes(rom)


def verify(batch, launch_id, epoch, image, mapper):
    _, _, steps, _ = BANK_CASES[mapper]
    writes = [(e['address'], e['value']) for e in batch if e['kind'] == 'write']
    assert writes == [(addr, value) for addr, value, _, _ in steps], writes
    rows = []
    for event in batch:
        f = event.get('fetch')
        if not f or f['address'] not in (0x200, 0x201, 0x4000, 0x4001):
            continue
        mapping = f['mapping']
        obs = event['processor_observation']
        offset = mapping['offset']
        assert mapping['memory_type'] == 'gbPrgRom' and mapping['bus_memory_type'] == 'gameboyMemory'
        assert mapping['bus_address'] == f['address'] and image[offset] == f['value']
        assert event.get('bank') == offset // BANK_SIZE, (event.get('bank'), offset)
        assert obs['runtime_generation'] == launch_id and obs['clock_epoch'] == epoch
        rows.append(dict(kind=event['kind'], pc=event['pc'], bus_address=f['address'], file_offset=offset,
                         value=f['value'], bank=offset // BANK_SIZE, tick=obs['clock']['value'],
                         ordinal=obs['instruction_ordinal'], reported_pc_bank=event.get('bank')))
    expected = []
    for bank, pc, opcode, operand in probes(mapper):
        offset = bank * BANK_SIZE + pc % BANK_SIZE
        expected.extend([('opcode_fetch', pc, pc, offset, opcode), ('operand_fetch', pc, pc+1, offset+1, operand)])
    assert [(r['kind'],r['pc'],r['bus_address'],r['file_offset'],r['value']) for r in rows] == expected, rows
    assert all(a['tick'] < b['tick'] for a,b in zip(rows, rows[1:]))
    assert all(a['ordinal'] == b['ordinal'] for a,b in zip(rows[::2], rows[1::2]))
    return dict(writes=writes, fetches=rows)
