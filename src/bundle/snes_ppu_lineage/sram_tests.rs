use super::*;

pub(super) const LO_8K: &str = "dd332c2d288c2bd66fc07e11786c6147c0b1e5e1166e0966cb39e1846721589a";

pub(super) fn cartridge(len: usize, header: usize, shift: u8) -> Vec<u8> {
    let mut rom = vec![0; len];
    rom[..ROM.len()].copy_from_slice(&ROM);
    rom[header + 0x25] = if header & 0x8000 == 0 { 0x20 } else { 0x21 };
    rom[header + 0x28] = shift;
    rom[header + 0x4d] = 0x80;
    rom
}

pub(super) fn mapping(header: usize, size: usize, pages: &str) -> Value {
    json!({"sram_header":header,"sram_size":size,"sram_pages_sha256":pages})
}

pub(super) fn position() -> Position {
    Position {
        sram_reads: Some(0),
        sram_writes: Some(0),
        ..Position::default()
    }
}

fn opened(rom: &[u8], query: Query) -> Ledger<'_> {
    let mut ledger = Ledger::new(rom, query, SRAM_BLOCK);
    ledger
        .check_fence(&mapping(0x7fb0, 8192, LO_8K), position())
        .unwrap();
    ledger.start_frame(0);
    ledger
}

fn writes() -> [Row; 4] {
    let mut rows = pair();
    for row in &mut rows[2..] {
        row.kind = Kind::SramWrite;
        row.bus = 0x700000 + row.offset;
    }
    rows
}

fn reads() -> [Row; 4] {
    let mut rows = vram();
    for row in rows.iter_mut().step_by(2) {
        row.kind = Kind::Sram;
        row.bus = 0xf12000 + row.offset;
    }
    rows
}

#[test]
fn size_and_aliases_are_bound_to_the_linear_cartridge_and_native_map() {
    // Independently computed page digests for the standard board families.
    for (len, header, shift, size, digest, bus, offset) in [
        (
            0x8000,
            0x7fb0,
            0,
            0,
            "0fbba07a833d4dcfc7024eaf313661a0ba8f80a05c6d29b8801c612e10e60dee",
            0x700001,
            None,
        ),
        (
            0x8000,
            0x7fb0,
            1,
            2048,
            "5d22333577d7e3d92a5280453e396a5703ad75a229599f4a2c30a336177c4202",
            0x70ffff,
            Some(0x7ff),
        ),
        (0x8000, 0x7fb0, 3, 8192, LO_8K, 0xf4ffff, Some(0x1fff)),
        (
            0x200000,
            0x7fb0,
            3,
            8192,
            "1241149c483ea0fd9618cc518a2e29e401ab37c18b0a78c1caf5f2a60c28e330",
            0xf48000,
            None,
        ),
        (
            0x408000,
            0x407fb0,
            3,
            8192,
            "1241149c483ea0fd9618cc518a2e29e401ab37c18b0a78c1caf5f2a60c28e330",
            0x7d6123,
            Some(0x123),
        ),
        (
            0x10000,
            0xffb0,
            7,
            131072,
            "5a0467fa1f0cc7077f02c4815f06ad96843b24ed233cffa62894cdebd74020e9",
            0xbf7fff,
            Some(0x1ffff),
        ),
        (
            0x410000,
            0x40ffb0,
            8,
            262144,
            "8e51a0e41df26bd461e01324f2af6d71b43b3b5b577a8a9b7225938419525f70",
            0x206000,
            None,
        ),
        (
            0x410000,
            0x40ffb0,
            9,
            262144,
            "d5403f52d605c0f59ea8bcbf85a24efa64366e02e4c10011fa9c2106da7d1eb9",
            0x206000,
            Some(0),
        ),
    ] {
        let rom = cartridge(len, header, shift);
        let fence = mapping(header, size, digest);
        let map = sram::Map::checked(&rom, &fence).unwrap();
        assert_eq!(map.offset(bus), offset);
        assert_eq!(map.offset(0x7e0010), None);
        assert_eq!(map.offset(0x7f0010), None);
        assert_eq!(map.description(), fence);
        assert!(sram::Map::checked(&rom, &mapping(header, size + 1, digest)).is_err());
        assert!(sram::Map::checked(&rom, &mapping(header ^ 0x8000, size, digest)).is_err());
        assert!(sram::Map::checked(&rom, &mapping(header, size, &"0".repeat(64))).is_err());
    }
}

#[test]
fn independent_fences_bind_the_new_profile_and_checked_totals() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    let mut l = opened(&rom, Query::default());
    l.compact();
    let fence = mapping(0x7fb0, 8192, LO_8K);
    for key in ["sram_header", "sram_size", "sram_pages_sha256"] {
        let mut other = fence.clone();
        other[key] = json!(0);
        assert!(l.check_fence(&other, position()).is_err());
    }
    assert!(l.check_fence(&fence, Position::default()).is_err());
    let mut pos = position();
    for kind in [17, 18] {
        let mut raw = [0u8; WIDTH];
        raw[30] = kind;
        let row = Row::decode(&raw, 1, &mut pos).unwrap();
        row.check_profile(SRAM_BLOCK).unwrap();
        for block in [BLOCK, CPU_BLOCK, STACK_BLOCK, INDEX_BLOCK, IMMEDIATE_BLOCK] {
            assert!(Row { actor: 0x80, ..row }.check_profile(block).is_err());
            assert!(Row { actor: 0x7f, ..row }.check_profile(block).is_err());
        }
        assert!(Row::decode(&raw, 1, &mut Position::default()).is_err());
    }
    assert_eq!(
        (pos.sram_reads, pos.sram_writes, pos.writes),
        (Some(1), Some(1), 0)
    );
    let mut old = Ledger::new(&rom, Query::default(), IMMEDIATE_BLOCK);
    assert!(old.check_fence(&fence, pos).is_err());
    assert!(old.memory("snesSaveRam").is_none());
    assert_eq!(l.memory("snesSaveRam").unwrap().len(), 8192);
}

#[test]
fn sram_dma_is_never_counted_as_direct_and_survives_compaction() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    let mut l = opened(
        &rom,
        Query {
            require_sram: true,
            ..Query::default()
        },
    );
    for row in writes()
        .into_iter()
        .chain(reads())
        .chain([usage(Reader::BgChr)])
    {
        l.observe(row).unwrap();
        l.compact();
    }
    let result = l.report(512).unwrap();
    assert_eq!(result["selected_reads_via_sram"], 7);
    assert_eq!(result["selected_reads_via_wram"], 0);
    assert_eq!(result["interval"]["sram_source_reads"], 2);
    assert_eq!(result["interval"]["sram_byte_writes"], 2);
    let s = &result["readers"]["bg_chr"];
    assert_eq!(s["via_sram_only"], 7);
    assert_eq!(s["both_direct"], 0);
    assert_eq!(s["mixed_paths"], 0);
    let low = &s["examples"][0]["low"];
    assert_eq!(low["file_offset"], 512);
    assert_eq!(low["sram_writes"], 1);
    assert_eq!(low["steps"][1]["kind"], "sram_write");
    assert_eq!(low["steps"][1]["bus_address"], 0x700100);
    assert_eq!(low["steps"][2]["bus_address"], 0xf12100);
    assert_eq!(low["steps"][2]["target_port"], 0x2118);
}

#[test]
fn physical_class_address_and_latest_value_are_all_required() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    let low = reads()[0];
    for row in [
        Row {
            bus: 0x7e0100,
            ..low
        },
        Row {
            offset: 0x2100,
            ..low
        },
        Row {
            offset: 0x101,
            ..low
        },
        Row { value: 0x96, ..low },
        Row {
            kind: Kind::Other,
            offset: u32::MAX,
            ..low
        },
        Row {
            kind: Kind::Rom,
            bus: 0xf08000,
            offset: 0,
            ..low
        },
        Row {
            kind: Kind::SramWrite,
            bus: 0x7e0100,
            owner: 0,
            ..low
        },
        Row {
            kind: Kind::SramWrite,
            owner: 1,
            ..low
        },
    ] {
        let mut l = opened(&rom, Query::default());
        for row in writes() {
            l.observe(row).unwrap();
        }
        assert!(l.observe(row).is_err(), "{row:?}");
    }
    let mut l = opened(&rom, Query::default());
    l.observe(low).unwrap();
    assert!(l.observe(Row { value: 0x96, ..low }).is_err());
}

#[test]
fn equal_cpu_and_reverse_dma_writes_replace_exactly_one_lane() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    for (actor, owner, opcode, gap) in [
        (0, 0x8108, 0x8e, "untracked_writer"),
        (0x87, 0, 0, "untracked_dma_source"),
    ] {
        let mut l = opened(
            &rom,
            Query {
                gap_sites: true,
                ..Query::default()
            },
        );
        let replacement = Row {
            actor,
            owner,
            opcode,
            ordinal: 5,
            master: 29,
            cpu: 3,
            bus: 0xf14100,
            ..writes()[2]
        };
        for row in writes()
            .into_iter()
            .chain([replacement])
            .chain(reads())
            .chain([usage(Reader::BgChr)])
        {
            l.observe(row).unwrap();
        }
        l.compact();
        let s = counts(&l, "bg_chr");
        assert_eq!(s["one_byte_resolved"], 7);
        assert_eq!(s["reads_with_sram"], 7);
        assert_eq!(s["rom_reads_via_sram"], 0);
        assert_eq!(s["unresolved_byte_reads"][gap], 7);
        let e = &s["examples"][0];
        assert_eq!(e["low"]["unresolved"], gap);
        assert!(e["low"]["prg_offset"].is_null());
        assert_eq!(e["low"]["steps"][0]["bus_address"], 0xf14100);
        assert_eq!(e["high"]["prg_offset"], 1);
    }
}

#[test]
fn initial_sram_is_unobserved_even_if_its_bytes_match_the_cartridge() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    let query = Query {
        example_gap: Some("sram_before_window".parse().unwrap()),
        gap_sites: true,
        ..Query::default()
    };
    assert!(Query {
        require_sram: true,
        ..query
    }
    .validate(1, 3)
    .is_err());
    let mut l = opened(&rom, query);
    for row in reads().into_iter().chain([usage(Reader::BgChr)]) {
        l.observe(row).unwrap();
    }
    let s = counts(&l, "bg_chr");
    assert_eq!(s["unresolved_byte_reads"]["sram_before_window"], 14);
    assert_eq!(s["reads_with_sram"], 7);
    assert_eq!(s["examples"][0]["low"]["sram_writes"], 0);
    let site = &s["gap_sites"]["sram_before_window"]["sites"][0];
    assert_eq!(site["site"]["actor"], "unobserved");
    assert!(site["first_step"].is_null());
    assert_eq!(l.memory("snesSaveRam").unwrap()[0x100].unwrap().value, 0x25);
}

#[test]
fn combined_requirement_selects_one_complete_read_not_disjoint_words() {
    let rom = cartridge(0x8000, 0x7fb0, 3);
    let query = Query {
        require_sram: true,
        require_wram: true,
        ..Query::default()
    };
    let mut l = opened(&rom, query);
    for row in writes()
        .into_iter()
        .chain(reads())
        .chain([usage(Reader::BgChr)])
    {
        l.observe(row).unwrap();
    }
    for row in pair()
        .into_iter()
        .chain(vram())
        .chain([usage(Reader::BgChr)])
    {
        l.observe(Row {
            cpu: row.cpu + 10,
            ..row
        })
        .unwrap();
    }
    assert!(l
        .report(0)
        .unwrap_err()
        .to_string()
        .contains("no single selected read"));
    for mut row in pair() {
        if row.kind == Kind::Rom {
            row.kind = Kind::Sram;
            row.bus = 0xf04100 + row.offset;
            row.offset += 0x100;
            row.opcode = 0xaf;
        }
        l.observe(Row {
            cpu: row.cpu + 20,
            ..row
        })
        .unwrap();
        l.compact();
    }
    for row in vram().into_iter().chain([usage(Reader::BgChr)]) {
        l.observe(Row {
            cpu: row.cpu + 20,
            ..row
        })
        .unwrap();
    }
    let result = l.report(0).unwrap();
    assert_eq!(result["selected_reads_via_wram"], 14);
    assert_eq!(result["selected_reads_via_sram"], 14);
    assert_eq!(result["selected_reads_via_sram_and_wram"], 7);
    let lane = &result["readers"]["bg_chr"]["examples"][0]["low"];
    assert_eq!(lane["sram_writes"], 1);
    assert_eq!(lane["wram_writes"], 1);
}
