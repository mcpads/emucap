"""Controlled SRAM producers and consumers for the SNES PPU lineage probe."""


def emit_palette(case, code, write, transfer, ports=None):
    # All $70:0100, $f1:2100 and $f0:4100 accesses alias physical byte $100.
    assert ports is None or case == "sram-load"
    store, load = ports or (0x700100, 0xF04100)
    if case != "sram-before":
        code.extend((0xC2, 0x20, 0xAD, 0x20, 0x84, 0x8F, *store.to_bytes(3, "little"), 0xE2, 0x20))
    if case == "sram-rewrite":
        # Set DBR, overwrite only the low lane with an equal STX, restore DBR.
        code.extend((0xA9, 0xF1, 0x48, 0xAB, 0xA2, 0x25, 0x8E, 0, 0x21, 0x4B, 0xAB))
    elif case == "sram-reverse":
        # Reverse DMA from WMDATA writes the same byte as the original STA.
        for i, v in enumerate((0, 0x10, 0)):
            write(0x2181 + i, v)
        transfer(0x2180, 0x80, 0xF12100, 1)
    if case in ("sram-direct", "sram-before"):
        return 0xF04100
    if case == "sram-load":
        code.extend((0xC2, 0x20, 0xAF, *load.to_bytes(3, "little"), 0x8D, 0, 0x12, 0xE2, 0x20))
    else:
        assert case in ("sram-mvn", "sram-rewrite", "sram-reverse")
        # MVN $f0:4100 -> $7e:1200. Restore the program bank and narrow registers.
        code.extend(
            (
                0xC2,
                0x30,
                0xA9,
                1,
                0,
                0xA2,
                0,
                0x41,
                0xA0,
                0,
                0x12,
                0x54,
                0x7E,
                0xF0,
                0x4B,
                0xAB,
                0xE2,
                0x30,
            )
        )
    return 0x7E1200


def check_sram(args, root, movie, *, fixture, capture, lookup, reseal):
    """Exercise actual aliases, both byte lanes and two independent equal-value overwrites."""
    cli = args.bin / "emucap"
    expected = None
    results = {}
    for case, gap in (
        ("sram-mvn", None),
        ("sram-load", None),
        ("sram-direct", None),
        ("sram-rewrite", "untracked_writer"),
        ("sram-reverse", "untracked_dma_source"),
        ("sram-before", "sram_before_window"),
    ):
        rom = root / (case + ".sfc")
        fixture(rom, palette_copy=case)
        path, _, record = capture(args, root / case, rom, args.frames, movie)
        key = (
            cli,
            path,
            record["manifest_sha256"],
            rom,
            "--frame",
            "2",
            "--reader",
            "palette",
            "--address",
            "0",
        )
        receipt = lookup(*key, "--gap-sites")
        interval = receipt["result"]["interval"]
        stats = receipt["result"]["readers"]["palette"]
        reads = stats["reads"]
        assert interval["sram_map"]["sram_size"] == 8192
        assert interval["sram_source_reads"] == 2
        assert interval["sram_byte_writes"] == (0 if case == "sram-before" else 3 if gap else 2)
        save = next(m for m in receipt["terminal_snapshots"] if m["memory_type"] == "snesSaveRam")
        assert save["length"] == 8192 and save["compared_bytes"] == 2
        assert stats["reads_with_sram"] == reads > 0
        assert stats["both_direct"] == 0
        example = stats["examples"][0]
        low, high = example["low"], example["high"]
        if case != "sram-before":
            palette = (path / "snapshots/cgram.bin").read_bytes()
            sram = (path / "snapshots/sram.bin").read_bytes()
            assert sram[0x100:0x102] == b"\x25\x96" and palette[:2] == b"\x25\x16"
            if expected is None:
                expected = sram, palette
            assert (sram, palette) == expected
            assert high["prg_offset"] == 0x421 and high["sram_writes"] == 1
        if gap:
            lookup(*key, "--require-sram", fail="complete ROM through SRAM")
            assert low["unresolved"] == gap and low["prg_offset"] is None
            assert stats["rom_reads_via_sram"] == 0
            assert stats["unresolved_byte_reads"] == {gap: reads * (2 if case == "sram-before" else 1)}
            (site,) = stats["gap_sites"][gap]["sites"]
            if case == "sram-before":
                assert site["site"] == {"actor": "unobserved"} and site["first_step"] is None
                assert low["sram_writes"] == high["sram_writes"] == 0
            else:
                first = low["steps"][0]
                assert first["kind"] == "sram_write" and first["bus_address"] == 0xF12100
                if case == "sram-reverse":
                    assert first["channel"] == 0 and "source_ordinal" not in first
                else:
                    assert first["opcode"] == 0x8E
        else:
            assert stats["rom_reads_via_sram"] == reads and low["prg_offset"] == 0x420
            for i, lane in enumerate((low, high)):
                origin, store, source = lane["steps"][:3]
                assert origin["kind"] == "rom" and origin["offset"] == 0x420 + i
                assert store["kind"] == "sram_write" and store["bus_address"] == 0x700100 + i
                assert source["kind"] == "sram" and source["bus_address"] == 0xF04100 + i
                assert source["offset"] == store["offset"] == 0x100 + i
                if case == "sram-direct":
                    assert source["target_port"] == 0x2122
                else:
                    assert source["opcode"] == (0x54 if case == "sram-mvn" else 0xAF)
            if case == "sram-direct":
                lookup(*key, "--require-sram")
                lookup(*key, "--require-sram", "--require-wram", fail="complete ROM through WRAM")
                assert stats["via_sram_only"] == reads and stats["both_via_wram"] == 0
            else:
                lookup(*key, "--require-sram", "--require-wram")
                assert stats["rom_reads_via_sram_and_wram"] == reads
        if case == "sram-mvn":
            results["rejected"] = reseal(cli, path, rom, args.block, sram=True)
        results[case] = {"manifest_sha256": record["manifest_sha256"], "reads": reads, "gap": gap}
    return results
