"""Generated cartridge checks for computed SNES palette words."""

from recording_archive import digest


def emit_palette(code, case):
    # X=2 makes it possible to catch a spurious unindexed address.
    indexed = case.startswith("arithmetic-indexed")
    address = 0x0E if indexed else 0x10
    code.extend((0xA2, 2, 0xC2, 0x20, 0xAD, 0x20, 0x84, 0x8D, 0x10, 0x12))
    # ASL $9625 -> $2c4a, C=1. ROL on the original word consumes that
    # carry. The value survives a DEC / INC round trip in physical WRAM.
    code.extend((0x0A, 0x3E if indexed else 0x2E, address, 0x12))
    code.extend((0xDE if indexed else 0xCE, address, 0x12))
    if indexed:
        code.extend((0x80, 1, 0xEA))  # BRA across a NOP
    code.extend((0xFE if indexed else 0xEE, address, 0x12))
    code.extend((0x1D if indexed else 0x0D, address, 0x12, 0x8D, 0, 0x12, 0xE2, 0x20))
    if case.endswith("-rewrite"):
        code.extend((0xA2, 0x4B, 0x8E, 0, 0x12))  # STX replaces just the low byte with the same value.


def check_arithmetic(args, root, movie, *, fixture, capture, lookup, reseal, indexed, previous):
    """Keep output bytes fixed and independently remove the producer and its observation."""
    name = "arithmetic-indexed" if indexed else "arithmetic"
    rom = root / f"{name}.sfc"
    fixture(rom, palette_copy=name)
    results = {}
    snapshots = None
    for case in ("complete", "legacy", "rewrite"):
        if case == "rewrite":
            rom = root / f"{name}-rewrite.sfc"
            fixture(rom, palette_copy=name + "-rewrite")
        block = previous if case == "legacy" else args.block
        path, _, record = capture(args, root / f"{name}-{case}", rom, args.frames, movie, block=block)
        wram = (path / "snapshots/wram.bin").read_bytes()
        assert wram[0x1200:0x1202] == wram[0x1210:0x1212] == bytes((0x4B, 0x2C))
        assert (path / "snapshots/cgram.bin").read_bytes()[:2] == bytes((0x4B, 0x2C))
        now = [digest(path / f"snapshots/{label}.bin") for label in ("wram", "vram", "cgram")]
        if snapshots is None:
            snapshots = now
        assert now == snapshots
        pin = record["manifest_sha256"]
        key = (args.bin / "emucap", path, pin, rom, "--frame", "2", "--reader", "palette", "--address", "0")
        receipt = lookup(*key)
        assert receipt["event_block"] == block
        stats = receipt["result"]["readers"]["palette"]
        (word,) = stats["examples"]
        n = stats["reads"]
        assert n == word["reads"] > 0 and word["word_value"] == 0x2C4B
        assert stats["both_via_wram"] == stats["both_direct"] == stats["mixed_paths"] == 0
        lookup(*key, "--require-wram", fail="no selected word")
        if case == "complete":
            assert stats["computed"] == n and stats["computed_byte_reads"] == 2 * n
            assert stats["computed_with_stz"] == stats["computed_without_prg"] == 0
            assert not stats["unresolved_byte_reads"]
            suffix = "absolute_x" if indexed else "absolute"
            expected = {"asl_a"} | {f"{op}_{suffix}" for op in ("rol", "inc", "dec", "ora")}
            for lane in ("low", "high"):
                calc = word[lane]["calculation"]
                assert set(calc["operations"]) == expected
                assert [c["prg_offset"] for c in calc["prg_inputs"]] == [0x420, 0x421]
                last = calc["last_operation"]
                assert last["operand_bus_address"] == 0x1210 and last["a_before"] == 0x2C4A
                assert last["opcode"] == (0x1D if indexed else 0x0D)
                assert last["result"] == last["operand"] == 0x2C4B
            assert lookup(*key, "--require-computed")["result"]["selected_computed_reads"] == n
            results["rejected"] = reseal(key[0], path, rom, block, arithmetic=True)
        else:
            assert stats.get("computed", 0) == 0
            if case == "rewrite":
                assert "calculation" not in word["low"] and word["high"]["calculation"]
                assert stats["computed_byte_reads"] == stats["one_byte_resolved"] == n
            else:
                assert stats.get("computed_byte_reads", 0) == 0
            error = "no selected read" if indexed or case == "rewrite" else "require the arithmetic profile"
            lookup(*key, "--require-computed", fail=error)
        results[case] = dict(pin=pin, reads=n, computed=stats.get("computed", 0))
    return results
