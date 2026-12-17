"""Iterate logical state rows from a previously verified EIB1 event."""

import struct


def varint(raw, pos):
    value = 0
    for bits in range(0, 70, 7):
        byte = raw[pos]
        pos += 1
        value |= (byte & 127) << bits
        if byte < 128:
            return value, pos
    raise AssertionError("invalid EIB1 varint")


def decoded_rows(ev, cells_expected):
    block = ev["payload"]
    raw = bytes.fromhex(block["block_hex"])
    magic, cells, count, first, tick = struct.unpack_from("<4sHHQQ", raw)
    assert (magic, cells, count, first, tick) == (
        b"EIB1",
        cells_expected,
        block["rows"],
        block["ordinal"],
        ev["clock"]["tick"],
    )
    state = bytearray(raw[24 : 24 + 4 * cells])
    yield first, tick, state
    pos = 24 + 4 * cells
    for i in range(1, count):
        dt, pos = varint(raw, pos)
        changed, pos = varint(raw, pos)
        tick += dt
        index = 0
        for _ in range(changed):
            gap, pos = varint(raw, pos)
            delta, pos = varint(raw, pos)
            index += gap
            old = struct.unpack_from("<I", state, 4 * index)[0]
            struct.pack_into("<I", state, 4 * index, old ^ delta)
            index += 1
        yield first + i, tick, state
    assert pos == len(raw)
