use super::ledger::{Gap, Kind, Origin};
use super::*;

const ROM: [u8; 4] = [0x25, 0x96, 0x25, 0x96];

fn read(cpu: u64, offset: u32, lane: u8) -> Row {
    Row {
        ordinal: cpu as u32,
        frame: 1,
        master: cpu * 10,
        cpu,
        bus: 0x808000 + offset,
        actor: lane,
        offset,
        owner: 0x8100,
        value: u16::from(ROM[offset as usize]),
        kind: Kind::Rom,
        opcode: 0xb9,
    }
}

fn store(source: Row) -> Row {
    Row {
        ordinal: source.ordinal + 1,
        cpu: source.cpu + 1,
        master: source.master + 4,
        bus: 0x800100 + source.offset,
        offset: 0x100 + source.offset,
        owner: 0x8103,
        opcode: 0x9f,
        kind: Kind::WramWrite,
        ..source
    }
}

fn pair() -> [Row; 4] {
    let lo = read(1, 0, 2);
    let hi = Row {
        ordinal: 2,
        ..read(1, 1, 3)
    };
    [
        lo,
        hi,
        Row {
            ordinal: 3,
            ..store(lo)
        },
        Row {
            ordinal: 4,
            ..store(hi)
        },
    ]
}

fn dma(i: u32, source: u32, target: u32, value: u16) -> Row {
    Row {
        ordinal: i,
        master: u64::from(i) * 10,
        frame: 1,
        cpu: 6,
        bus: 0x7e0000 + source,
        actor: 0x87,
        offset: source,
        owner: target,
        value,
        kind: Kind::Wram,
        opcode: 0,
    }
}

fn transfer(r: Row, offset: u32, kind: Kind) -> Row {
    Row {
        ordinal: r.ordinal + 1,
        master: r.master + 4,
        owner: r.ordinal,
        bus: r.owner,
        offset,
        kind,
        ..r
    }
}

fn usage(reader: Reader) -> Row {
    Row {
        frame: 1,
        master: 100,
        cpu: 6,
        ordinal: 9,
        bus: if reader == Reader::ObjChr { 0x40001 } else { 1 },
        actor: 0,
        offset: 0,
        owner: 7,
        opcode: 0,
        kind: Kind::Use(reader),
        value: 0x9625,
    }
}

fn vram() -> [Row; 4] {
    let lo = dma(5, 0x100, 0x2118, 0x25);
    let hi = dma(7, 0x101, 0x2119, 0x96);
    [
        lo,
        transfer(lo, 0, Kind::VramWrite),
        hi,
        transfer(hi, 1, Kind::VramWrite),
    ]
}

fn index_ledger(query: Query) -> Ledger<'static> {
    Ledger::new(&ROM, query, INDEX_BLOCK)
}

fn replay(rows: impl IntoIterator<Item = Row>) -> Result<Ledger<'static>> {
    let mut ledger = index_ledger(Query {
        examples: 4,
        ..Query::default()
    });
    ledger.start_frame(0);
    for r in rows {
        ledger.observe(r)?;
    }
    Ok(ledger)
}

fn counts(l: &Ledger<'_>, reader: &str) -> Value {
    l.report(0).unwrap()["readers"][reader].take()
}

#[test]
fn both_lda_lanes_survive_mirror_and_independent_renderer_views() {
    let mut l = replay(pair().into_iter().chain(vram())).unwrap();
    for reader in [Reader::BgChr, Reader::BgMap, Reader::ObjChr] {
        l.observe(usage(reader)).unwrap();
    }
    let stats = counts(&l, "bg_chr");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["distinct_prg_offsets"], 2);
    assert_eq!(stats["distinct_words_via_wram"], 1);
    let word = &stats["examples"][0];
    assert_eq!(word["low"]["prg_offset"], 0);
    assert_eq!(word["high"]["prg_offset"], 1);
    assert_eq!(word["low"]["steps"][1]["bus_address"], 0x800100);
    assert_eq!(word["low"]["steps"][2]["bus_address"], 0x7e0100);
    assert_eq!(word["low"]["steps"][3]["channel"], 7);
    assert_eq!(counts(&l, "bg_map")["both_via_wram"], 7);
    assert_eq!(counts(&l, "obj_chr")["both_via_wram"], 7);
    assert!(l.observe(usage(Reader::BgChr)).is_err());
}

#[test]
fn equal_wram_data_from_a_different_rom_address_replaces_the_old_link() {
    let mut l = replay(pair()).unwrap();
    let other = read(3, 2, 1);
    l.observe(other).unwrap();
    l.observe(Row {
        bus: 0x100,
        offset: 0x100,
        ..store(other)
    })
    .unwrap();
    for row in vram() {
        l.observe(row).unwrap();
    }
    l.observe(usage(Reader::BgChr)).unwrap();
    let summary = l.report(512).unwrap();
    let low = &summary["readers"]["bg_chr"]["examples"][0]["low"];
    assert_eq!(low["prg_offset"], 2);
    assert_eq!(low["file_offset"], 514);
}

#[test]
fn same_value_non_copy_writes_and_intervening_dispatches_break_proof() {
    for change in [
        Row {
            actor: 0,
            opcode: 0x8e,
            cpu: 3,
            ..store(read(1, 0, 1))
        },
        Row {
            cpu: 4,
            ..store(read(1, 0, 1))
        },
        Row {
            actor: 0x7f,
            opcode: 0,
            owner: u32::MAX,
            cpu: 3,
            ..store(read(1, 0, 1))
        },
        Row {
            actor: 0xc3,
            opcode: 0,
            owner: 0,
            cpu: 3,
            ..store(read(1, 0, 1))
        },
    ] {
        let l = replay(
            pair()
                .into_iter()
                .chain([change])
                .chain(vram())
                .chain([usage(Reader::ObjChr)]),
        )
        .unwrap();
        let stats = counts(&l, "obj_chr");
        assert_eq!(stats["one_byte_resolved"], 7);
        assert!(stats["examples"][0]["low"]["prg_offset"].is_null());
        assert_eq!(stats["both_via_wram"], 0);
    }
    let source = read(1, 0, 1);
    let mut l = replay([
        source,
        Row {
            cpu: 3,
            ..store(source)
        },
    ])
    .unwrap();
    assert_eq!(
        l.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Unknown(Gap::NoAdjacentLoad)
    );
    let mut skipped = read(8, 1, 1);
    skipped.value ^= 1;
    assert!(l.observe(skipped).is_err());
}

#[test]
fn store_zero_is_a_constant_even_after_dma_and_never_a_cartridge_match() {
    for opcode in [0x64, 0x74, 0x9c, 0x9e] {
        let clear = Row {
            actor: 0,
            value: 0,
            bus: 0x100,
            opcode,
            ..store(read(1, 0, 1))
        };
        assert!(replay([Row { value: 1, ..clear }]).is_err());
        let mut ledger = replay([clear]).unwrap();
        ledger.compact();
        let source = dma(5, 0x100, 0x2118, 0);
        for row in [
            source,
            transfer(source, 0, Kind::VramWrite),
            Row {
                value: 0,
                ..usage(Reader::Mode7Map)
            },
        ] {
            ledger.observe(row).unwrap();
        }
        let stats = counts(&ledger, "mode7_map");
        assert_eq!(stats["reads_from_stz"], 7);
        assert_eq!(stats["unresolved"], 7);
        assert_eq!(stats["unresolved_byte_reads"]["store_zero"], 7);
        assert_eq!(stats["via_wram"], 0);
        assert_eq!(stats["distinct_prg_offsets"], 0);
        let byte = &stats["examples"][0]["byte"];
        assert_eq!(byte["unresolved"], "store_zero");
        assert_eq!(byte["steps"][0]["opcode"], opcode);
        assert!(byte["file_offset"].is_null());
    }
}

#[test]
fn a_zero_word_needs_two_stz_origins_even_if_an_overwrite_preserves_its_value() {
    let zero = Row {
        actor: 0,
        opcode: 0x9c,
        value: 0,
        kind: Kind::VramWrite,
        bus: 0x2118,
        ..read(2, 0, 1)
    };
    let high = Row {
        bus: 0x2119,
        offset: 1,
        ordinal: 3,
        ..zero
    };
    let mut word = Row {
        value: 0,
        ..usage(Reader::BgMap)
    };
    let mut ledger = replay([zero, high, word]).unwrap();
    assert_eq!(counts(&ledger, "bg_map")["reads_from_stz"], 7);
    ledger.compact();
    ledger
        .observe(Row {
            cpu: 7,
            master: 110,
            ordinal: 10,
            opcode: 0x8e,
            ..high
        })
        .unwrap();
    word.cpu = 7;
    word.master = 115;
    word.ordinal = 11;
    ledger.observe(word).unwrap();
    let stats = counts(&ledger, "bg_map");
    assert_eq!(stats["reads_from_stz"], 7);
    assert_eq!(stats["neither_resolved"], 14);
    assert_eq!(stats["unresolved_byte_reads"]["store_zero"], 21);
    assert_eq!(stats["unresolved_byte_reads"]["untracked_writer"], 7);
}

#[test]
fn stz_high_cgdata_commit_does_not_claim_the_latched_byte() {
    let low = dma(5, 0x100, 0x2122, 0x25);
    let latch = transfer(low, u32::MAX, Kind::CgramLatch);
    let mut ledger = replay(pair().into_iter().chain([low, latch])).unwrap();
    ledger
        .observe(Row {
            cpu: 7,
            master: 70,
            actor: 0,
            owner: 0x8123,
            opcode: 0x9c,
            ordinal: 7,
            ..transfer(low, 0, Kind::CgramWrite)
        })
        .unwrap();
    ledger
        .observe(Row {
            cpu: 7,
            value: 0x25,
            ..usage(Reader::Palette)
        })
        .unwrap();
    let stats = counts(&ledger, "palette");
    assert_eq!(stats["one_byte_resolved"], 7);
    assert_eq!(stats["reads_from_stz"], 0);
    assert_eq!(stats["examples"][0]["low"]["prg_offset"], 0);
    assert_eq!(stats["examples"][0]["high"]["unresolved"], "store_zero");
}

#[test]
fn cgram_commits_latched_low_and_masked_high_only_on_second_write() {
    let mut l = replay(pair()).unwrap();
    let first = dma(5, 0x100, 0x2122, 0x25);
    let second = dma(7, 0x101, 0x2122, 0x96);
    l.observe(first).unwrap();
    l.observe(transfer(first, u32::MAX, Kind::CgramLatch))
        .unwrap();
    let before = Row {
        value: 0,
        ..usage(Reader::Palette)
    };
    l.observe(before).unwrap();
    l.start_frame(6);
    l.observe(second).unwrap();
    l.observe(Row {
        value: 0x1625,
        ..transfer(second, 0, Kind::CgramWrite)
    })
    .unwrap();
    l.observe(Row {
        value: 0x1625,
        frame: 2,
        ..before
    })
    .unwrap();
    let stats = counts(&l, "palette");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["neither_resolved"], 7);
    assert_eq!(stats["examples"][0]["high"]["value"], 0x16);
    assert_eq!(stats["examples"][0]["high"]["steps"][0]["value"], 0x96);
    assert_eq!(
        stats["examples"][0]["low"]["steps"][3]["kind"],
        "cgram_latch"
    );
}

#[test]
fn a_new_ppu_commit_starts_a_new_word_even_if_the_value_did_not_change() {
    let mut l = replay(pair().into_iter().chain(vram())).unwrap();
    let sample = usage(Reader::BgChr);
    l.observe(sample).unwrap();
    l.observe(Row {
        opcode: 0x8e,
        owner: 0x8109,
        cpu: 8,
        actor: 0,
        ..vram()[1]
    })
    .unwrap();
    l.observe(sample).unwrap();
    let stats = counts(&l, "bg_chr");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["one_byte_resolved"], 7);
    assert_eq!(stats["first_uses"], 2);
}

#[test]
fn dma_to_wram_port_then_block_move_then_dma_does_not_skip_writers() {
    for opcode in [0x54, 0x44] {
        let mut l = index_ledger(Query::default());
        l.start_frame(0);
        let dma_read = Row {
            actor: 0x82,
            owner: 0x2180,
            opcode: 0,
            ..read(1, 0, 1)
        };
        l.observe(dma_read).unwrap();
        l.observe(transfer(dma_read, 0x101, Kind::WramWrite))
            .unwrap();
        for i in 0..80 {
            let r = Row {
                ordinal: 3 + i * 2,
                kind: Kind::Wram,
                opcode,
                offset: 0x101 + i,
                bus: 0x7e0101 + i,
                ..read(2 + u64::from(i), 0, 1)
            };
            l.observe(r).unwrap();
            l.observe(Row {
                ordinal: r.ordinal + 1,
                kind: Kind::WramWrite,
                bus: r.bus + 1,
                offset: r.offset + 1,
                ..r
            })
            .unwrap();
        }
        let low = Row {
            cpu: 82,
            ..dma(163, 0x151, 0x2118, 0x25)
        };
        let high = Row {
            actor: 0xc2,
            owner: 0x2119,
            opcode: 0,
            ordinal: 165,
            ..read(82, 1, 1)
        };
        for r in [
            low,
            transfer(low, 0, Kind::VramWrite),
            high,
            transfer(high, 1, Kind::VramWrite),
            usage(Reader::BgMap),
        ] {
            l.observe(r).unwrap();
        }
        let s = counts(&l, "bg_map");
        assert_eq!(s["mixed_paths"], 7);
        let low = &s["examples"][0]["low"];
        assert_eq!(low["wram_writes"], 81);
        assert_eq!(low["steps"][0]["kind"], "rom");
        assert_eq!(low["omitted_after_first_step"], 140);
    }
}

#[test]
fn malformed_source_owner_and_dma_pairs_are_rejected() {
    let load = read(1, 0, 1);
    let commit = store(load);
    for bad in [
        Row { value: 0, ..load },
        Row {
            bus: 0x7e0000,
            ..load
        },
        Row {
            opcode: 0xa9,
            ..load
        },
        Row { actor: 0, ..load },
        Row { offset: 5, ..load },
        Row {
            offset: 1,
            ..commit
        },
        Row { value: 0, ..commit },
        Row { actor: 4, ..commit },
        Row {
            opcode: 0x8e,
            ..commit
        },
    ] {
        let mut l = index_ledger(Query::default());
        if bad.kind == Kind::WramWrite {
            l.observe(load).unwrap();
        }
        assert!(l.observe(bad).is_err(), "{bad:?}");
    }
    let [r, w, _, _] = vram();
    for bad in [
        Row { actor: 0x81, ..w },
        Row { actor: 0xc7, ..w },
        Row { owner: 7, ..w },
        Row { bus: 0x2119, ..w },
        Row { cpu: 9, ..w },
        Row { value: 0, ..w },
        Row { offset: 1, ..w },
    ] {
        let mut l = replay(pair().into_iter().chain([r])).unwrap();
        assert!(l.observe(bad).is_err(), "{bad:?}");
    }
    let mut l = replay(pair()).unwrap();
    assert!(l.observe(Row { value: 0, ..r }).is_err());
    assert!(l.observe(w).is_err());
}

#[test]
fn wrong_cgram_latch_or_renderer_value_never_becomes_a_match() {
    let latch = Row {
        opcode: 0x8d,
        owner: 0x808a,
        actor: 1,
        kind: Kind::CgramLatch,
        bus: 0x2122,
        offset: u32::MAX,
        ..read(2, 0, 1)
    };
    let mut l = replay([latch]).unwrap();
    assert!(l
        .observe(Row {
            cpu: 4,
            kind: Kind::CgramWrite,
            offset: 0,
            value: 0x1626,
            ..latch
        })
        .is_err());
    let mut l = replay(pair().into_iter().chain(vram())).unwrap();
    assert!(l
        .observe(Row {
            value: 0x9626,
            ..usage(Reader::BgChr)
        })
        .is_err());
}

#[test]
fn a_missing_producer_remains_unknown_across_queries_and_frames() {
    let q = Query {
        reader: Some(Reader::Palette),
        address: Some(2),
        frame: Some(2),
        require_wram: true,
        ..Query::default()
    };
    assert!(q.validate(1, 3).is_ok());
    assert!(q.validate(1, 2).is_err());
    for bad in [
        Query {
            address: Some(1),
            ..q
        },
        Query {
            address: Some(512),
            ..q
        },
        Query { reader: None, ..q },
        Query { examples: 17, ..q },
    ] {
        assert!(bad.validate(1, 3).is_err());
    }
    let mut l = index_ledger(q);
    let sample = Row {
        offset: 2,
        value: 0x123,
        ..usage(Reader::Palette)
    };
    l.start_frame(0);
    l.observe(sample).unwrap();
    l.start_frame(6);
    l.observe(Row { frame: 2, ..sample }).unwrap();
    assert!(l.report(0).is_err());
    let mut l = replay(vram().into_iter().chain([usage(Reader::BgChr)])).unwrap();
    assert_eq!(
        counts(&l, "bg_chr")["unresolved_byte_reads"]["wram_before_window"],
        14
    );
    l.start_frame(7);
    assert!(l
        .observe(Row {
            value: 12,
            ..usage(Reader::BgChr)
        })
        .is_err());
}

#[test]
fn example_gap_selects_the_first_matching_version_without_changing_totals() {
    let run = |example_gap| {
        let mut l = index_ledger(Query {
            example_gap,
            ..Query::default()
        });
        l.start_frame(0);
        for row in pair().into_iter().chain(vram()) {
            l.observe(row).unwrap();
        }
        l.observe(usage(Reader::BgChr)).unwrap();
        for offset in [2, 0, 4] {
            if offset == 0 {
                l.observe(Row {
                    actor: 0,
                    opcode: 0x8e,
                    offset: 0,
                    cpu: 7,
                    bus: 0x2118,
                    kind: Kind::VramWrite,
                    ..store(read(1, 0, 1))
                })
                .unwrap();
            }
            l.observe(Row {
                offset,
                ..usage(Reader::BgChr)
            })
            .unwrap();
        }
        l.compact();
        counts(&l, "bg_chr")
    };
    let mut full = run(None);
    assert_eq!(full["both_via_wram"], 7);
    assert_eq!(full["one_byte_resolved"], 7);
    assert_eq!(full["neither_resolved"], 14);
    assert_eq!(full["examples"][0]["low"]["prg_offset"], 0);
    full.as_object_mut().unwrap().remove("examples");
    for (name, expected) in [
        ("ppu_before_window", Some(2)),
        ("untracked_writer", Some(0)),
        ("no_adjacent_load", None),
    ] {
        let gap = name.parse::<Gap>().unwrap();
        assert_eq!(serde_json::to_value(gap).unwrap(), name);
        let mut filtered = run(Some(gap));
        let examples = filtered
            .as_object_mut()
            .unwrap()
            .remove("examples")
            .unwrap();
        assert_eq!(filtered, full);
        assert_eq!(examples[0]["byte_offset"].as_u64(), expected);
        if expected.is_some() {
            assert_eq!(examples[0]["low"]["unresolved"], name);
        }
    }
    assert!("unknown".parse::<Gap>().is_err());
    let q = Query {
        example_gap: Some(Gap::OtherRead),
        ..Query::default()
    };
    assert!(q.validate(1, 2).is_ok());
    assert!(Query { examples: 0, ..q }.validate(1, 2).is_err());
    assert!(Query {
        require_wram: true,
        ..q
    }
    .validate(1, 2)
    .is_err());
}

#[test]
fn gap_sites_count_each_lane_at_its_original_instruction_through_compaction() {
    let run = |gap_sites, frame, examples| {
        let mut ledger = index_ledger(Query {
            reader: Some(Reader::BgChr),
            gap_sites,
            frame,
            examples,
            ..Query::default()
        });
        ledger.start_frame(0);
        let low = Row {
            actor: 0,
            opcode: 0x9c,
            value: 0,
            ..store(read(1, 0, 1))
        };
        let high = Row {
            cpu: 3,
            actor: 0,
            opcode: 0x8e,
            owner: 0x8106,
            ordinal: 3,
            master: 30,
            ..store(read(1, 1, 1))
        };
        for row in [low, high] {
            ledger.observe(row).unwrap();
        }
        ledger.compact();
        for mut row in vram() {
            if row.offset == 0x100 || row.offset == 0 {
                row.value = 0;
            }
            ledger.observe(row).unwrap();
        }
        let word = Row {
            value: 0x9600,
            ..usage(Reader::BgChr)
        };
        ledger.observe(word).unwrap();
        ledger.compact();
        ledger.start_frame(6);
        ledger
            .observe(Row {
                frame: 2,
                ordinal: 10,
                master: 110,
                owner: 3,
                ..word
            })
            .unwrap();
        // A later same-value replacement cannot change a retained example.
        ledger
            .observe(Row {
                frame: 2,
                cpu: 7,
                ordinal: 11,
                master: 120,
                owner: 0x810a,
                ..high
            })
            .unwrap();
        ledger.compact();
        counts(&ledger, "bg_chr")
    };
    let baseline = run(false, None, 0);
    assert!(baseline.get("gap_sites").is_none());
    let mut grouped = run(true, None, 0);
    let sites = grouped
        .as_object_mut()
        .unwrap()
        .remove("gap_sites")
        .unwrap();
    assert_eq!(grouped, baseline);
    for (gap, pc, lane) in [
        ("store_zero", 0x8103, "low"),
        ("untracked_writer", 0x8106, "high"),
    ] {
        let entries = &sites[gap]["sites"];
        assert_eq!(entries.as_array().unwrap().len(), 1);
        let entry = &entries[0];
        assert_eq!(entry["site"]["actor"], "cpu");
        assert_eq!(entry["site"]["pc"], pc);
        assert_eq!(entry["first_step"]["pc"], pc);
        assert_eq!(entry["first_step"]["kind"], "wram_write");
        assert_eq!(entry["first_use"]["lane"], lane);
        assert_eq!(entry["first_use"]["frame"], 1);
        assert_eq!(entry["byte_reads"], 10);
        assert_eq!(sites[gap]["other_byte_reads"], 0);
    }
    let filtered = run(true, Some(2), 1);
    let high = &filtered["gap_sites"]["untracked_writer"]["sites"][0];
    assert_eq!(high["byte_reads"], 3);
    assert_eq!(high["first_use"]["frame"], 2);
    assert_eq!(
        high["first_step"],
        filtered["examples"][0]["high"]["steps"][0]
    );
}

#[test]
fn gap_sites_never_name_a_reader_or_commit_as_a_missing_opening_writer() {
    let mut ledger = index_ledger(Query {
        gap_sites: true,
        example_gap: Some(Gap::WramBeforeWindow),
        ..Query::default()
    });
    ledger.start_frame(0);
    let high = dma(5, 0x101, 0x2122, 0x16);
    for row in [
        high,
        Row {
            value: 0x1625,
            ..transfer(high, 0, Kind::CgramWrite)
        },
        Row {
            value: 0x1625,
            ..usage(Reader::Palette)
        },
        Row {
            offset: 2,
            ordinal: 10,
            value: 0x1625,
            ..usage(Reader::Palette)
        },
    ] {
        ledger.observe(row).unwrap();
    }
    ledger.compact();
    let result = counts(&ledger, "palette");
    assert_eq!(result["examples"].as_array().unwrap().len(), 1);
    for (gap, n) in [
        ("ppu_before_window", 14),
        ("wram_before_window", 7),
        ("latch_before_window", 7),
    ] {
        let first = &result["gap_sites"][gap]["sites"][0];
        assert_eq!(first["site"], json!({"actor":"unobserved"}));
        assert!(first["first_step"].is_null());
        assert_eq!(first["byte_reads"], n);
    }
}

#[test]
fn gap_sites_distinguish_dma_and_hdma_channels_without_claiming_a_cpu() {
    let mut ledger = index_ledger(Query {
        gap_sites: true,
        ..Query::default()
    });
    ledger.start_frame(0);
    for (n, actor) in [0x87, 0xc7, 0xc1, 0x87].into_iter().enumerate() {
        let source = Row {
            actor,
            kind: Kind::Other,
            bus: 0x700123,
            offset: u32::MAX,
            ..dma(n as u32 * 3 + 1, 0, 0x2118, 0x25)
        };
        for row in [
            source,
            transfer(source, 0, Kind::VramWrite),
            Row {
                ordinal: source.ordinal + 2,
                master: source.master + 8,
                value: 0x25,
                ..usage(Reader::Mode7Map)
            },
        ] {
            ledger.observe(row).unwrap();
        }
        ledger.compact();
    }
    let result = counts(&ledger, "mode7_map");
    let sites = result["gap_sites"]["other_read"]["sites"]
        .as_array()
        .unwrap();
    assert_eq!(sites.len(), 3);
    for (s, (channel, hdma, n)) in sites
        .iter()
        .zip([(7, false, 14), (7, true, 7), (1, true, 7)])
    {
        assert_eq!(
            s["site"],
            json!({"actor":"dma","channel":channel,"hdma":hdma})
        );
        assert_eq!(s["byte_reads"], n);
        assert_eq!(s["first_use"]["lane"], "byte");
        assert_eq!(s["first_step"]["kind"], "other");
    }
}

#[test]
fn subsequent_dma_does_not_own_a_missing_reverse_dma_or_non_instruction_origin() {
    let mut ledger = index_ledger(Query {
        gap_sites: true,
        ..Query::default()
    });
    ledger.start_frame(0);
    let lo = Row {
        actor: 0xc3,
        owner: 0,
        opcode: 0,
        ..store(read(1, 0, 1))
    };
    let hi = Row {
        actor: 0x7f,
        owner: u32::MAX,
        opcode: 0,
        ordinal: 3,
        master: 18,
        ..store(read(1, 1, 1))
    };
    for row in [lo, hi]
        .into_iter()
        .chain(vram())
        .chain([usage(Reader::ObjChr)])
    {
        ledger.observe(row).unwrap();
    }
    let stats = counts(&ledger, "obj_chr");
    let groups = &stats["gap_sites"];
    let reverse = &groups["untracked_dma_source"]["sites"][0];
    assert_eq!(
        reverse["site"],
        json!({"actor":"dma","channel":3,"hdma":true})
    );
    assert_eq!(reverse["byte_reads"], 7);
    assert_eq!(reverse["first_step"]["kind"], "wram_write");
    let other = &groups["untracked_writer"]["sites"][0];
    assert_eq!(other["site"], json!({"actor":"non_instruction"}));
    assert_eq!(other["byte_reads"], 7);
    assert!(other["first_step"].get("pc").is_none());
}

#[test]
fn gap_site_overflow_keeps_exact_counts_for_retained_and_later_sites() {
    let mut ledger = index_ledger(Query {
        gap_sites: true,
        ..Query::default()
    });
    ledger.start_frame(0);
    for (n, i) in (0..18u32).chain([16, 0]).enumerate() {
        let write = Row {
            ordinal: 2 * n as u32 + 1,
            cpu: n as u64 + 1,
            master: 10 * n as u64 + 1,
            kind: Kind::VramWrite,
            bus: 0x2118,
            offset: 0,
            owner: 0x8100 + 3 * i,
            ..store(read(1, 0, 1))
        };
        ledger.observe(write).unwrap();
        ledger
            .observe(Row {
                ordinal: write.ordinal + 1,
                cpu: write.cpu,
                master: write.master + 1,
                value: 0x25,
                ..usage(Reader::Mode7Map)
            })
            .unwrap();
        ledger.compact();
    }
    let result = counts(&ledger, "mode7_map");
    let summary = &result["gap_sites"]["no_adjacent_load"];
    let sites = summary["sites"].as_array().unwrap();
    assert_eq!(sites.len(), 16);
    assert_eq!(sites[0]["byte_reads"], 14);
    assert_eq!(sites[15]["byte_reads"], 7);
    assert_eq!(summary["other_byte_reads"], 21);
    assert_eq!(result["unresolved_byte_reads"]["no_adjacent_load"], 140);
}

#[test]
fn data_lanes_and_clock_frontier_are_strict() {
    let mut p = Position {
        master: 15,
        cpu: 20,
        ..Position::default()
    };
    let mut raw = [0u8; WIDTH];
    raw[30] = 4;
    assert!(Row::decode(&raw, 1, &mut p).is_err());
    raw[..8].copy_from_slice(&16u64.to_le_bytes());
    raw[8..16].copy_from_slice(&19u64.to_le_bytes());
    assert!(Row::decode(&raw, 1, &mut p).is_err());
    raw[8..16].copy_from_slice(&20u64.to_le_bytes());
    let row = Row::decode(&raw, 1, &mut p).unwrap();
    assert_eq!((row.ordinal, p.writes, p.master), (1, 1, 16));
    raw[30] = 17;
    assert!(Row::decode(&raw, 1, &mut p).is_err());
    let mut l = replay([read(1, 0, 2)]).unwrap();
    assert!(l.observe(read(1, 3, 3)).is_err());
    assert!(replay([read(1, 1, 3)]).is_err());
    assert!(replay([read(1, 0, 1), read(1, 1, 1)]).is_err());
}

fn preserved(cpu: u64, opcode: u8) -> Row {
    Row {
        frame: 1,
        cpu,
        master: cpu * 10,
        ordinal: cpu as u32,
        opcode,
        actor: 0,
        owner: 0x8110 + cpu as u32,
        bus: 0x8110 + cpu as u32,
        offset: u32::MAX,
        value: 0x9625,
        kind: Kind::PreserveA,
    }
}

#[test]
fn plx_and_rep_preserve_the_loaded_low_byte_without_inventing_a_high_byte() {
    let source = read(1, 0, 1);
    let low = Row {
        cpu: 4,
        master: 44,
        actor: 2,
        ordinal: 4,
        ..store(source)
    };
    let high = Row {
        actor: 3,
        ordinal: 5,
        bus: low.bus + 1,
        offset: low.offset + 1,
        value: 0x96,
        ..low
    };
    let mut ledger = replay([source, preserved(2, 0xfa)]).unwrap();
    ledger.compact();
    ledger.start_frame(2);
    for row in [preserved(3, 0xc2), low, high]
        .into_iter()
        .chain(vram())
        .chain([usage(Reader::ObjChr)])
    {
        ledger.observe(row).unwrap();
    }
    let stats = counts(&ledger, "obj_chr");
    assert_eq!(stats["one_byte_resolved"], 7);
    let word = &stats["examples"][0];
    assert_eq!(word["low"]["prg_offset"], 0);
    assert_eq!(word["low"]["steps"][1]["opcode"], 0xfa);
    assert_eq!(word["low"]["steps"][2]["accumulator_before"], 0x9625);
    assert!(word["high"]["prg_offset"].is_null());
    let gap = replay(
        [source, preserved(3, 0xc2), low, high]
            .into_iter()
            .chain(vram())
            .chain([usage(Reader::ObjChr)]),
    )
    .unwrap();
    assert_eq!(counts(&gap, "obj_chr")["neither_resolved"], 7);
}

#[test]
fn a_width_change_needs_the_matching_flag_instruction_on_this_chain() {
    let [lo, hi, ..] = pair();
    let byte = read(1, 0, 1);
    for (sources, actor, allowed) in [(vec![lo, hi], 1, 0xe2), (vec![byte], 2, 0xc2)] {
        for opcode in [0xfa, 0xc2, 0xe2] {
            let commit = Row {
                cpu: 4,
                master: 46,
                ordinal: 5,
                actor,
                ..store(byte)
            };
            let l = replay(sources.iter().copied().chain([
                preserved(2, opcode),
                preserved(3, 0xea),
                commit,
            ]))
            .unwrap();
            let root = l.memory("snesWorkRam").unwrap()[0x100].unwrap().root;
            assert_eq!(
                root,
                if opcode == allowed {
                    Origin::Direct(0)
                } else {
                    Origin::Unknown(Gap::NoAdjacentLoad)
                }
            );
        }
    }
    let next = read(3, 0, 1);
    let l = replay([
        byte,
        preserved(2, 0xc2),
        next,
        preserved(4, 0xfa),
        Row {
            cpu: 5,
            actor: 2,
            ..store(next)
        },
    ])
    .unwrap();
    assert_eq!(
        l.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Unknown(Gap::NoAdjacentLoad)
    );
}

#[test]
fn accumulator_markers_require_real_lanes_dispatches_and_non_writing_opcodes() {
    let src = read(1, 0, 1);
    let plx = preserved(2, 0xfa);
    for invalid in [
        Row {
            value: 0x9624,
            ..plx
        },
        Row { actor: 0x80, ..plx },
        Row {
            opcode: 0x29,
            ..plx
        },
        Row {
            owner: 0x8765,
            ..plx
        },
        Row { offset: 9, ..plx },
    ] {
        assert!(replay([src, invalid]).is_err());
    }
    assert!(replay([src, plx, plx]).is_err());
    let [lo, hi, ..] = pair();
    assert!(replay([
        lo,
        hi,
        Row {
            value: 0x9525,
            ..plx
        }
    ])
    .is_err());
    for opcode in [0xfa, 0x7a, 0xab, 0x2b, 0xc2, 0xe2, 0xea] {
        assert!(replay([lo, hi, preserved(2, opcode)]).is_ok());
    }
    let mut raw = [0u8; WIDTH];
    raw[30] = 16;
    raw[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(Row::decode(&raw, 1, &mut Position::default()).is_err());
}

fn operand(cpu: u64, lane: u8) -> Row {
    Row {
        owner: 0x808001,
        opcode: 0xa9,
        ..read(cpu, if lane == 3 { 3 } else { 2 }, lane)
    }
}

fn observe_immediate(rows: impl IntoIterator<Item = Row>) -> Result<Ledger<'static>> {
    let mut ledger = Ledger::new(
        &ROM,
        Query {
            examples: 4,
            ..Query::default()
        },
        IMMEDIATE_BLOCK,
    );
    ledger.start_frame(0);
    for row in rows {
        ledger.observe(row)?;
        ledger.compact();
    }
    Ok(ledger)
}

#[test]
fn only_the_immediate_profile_can_follow_a_serviced_operand() {
    let [_, _, low, high] = pair();
    let lo = operand(1, 2);
    let hi = Row {
        ordinal: 2,
        ..operand(1, 3)
    };
    for old in [BLOCK, CPU_BLOCK, STACK_BLOCK, INDEX_BLOCK] {
        for row in [lo, hi, operand(1, 1)] {
            assert!(row.check_profile(old).is_err());
        }
    }
    let ledger = observe_immediate(
        [lo, hi, low, high]
            .into_iter()
            .chain(vram())
            .chain([usage(Reader::BgChr)]),
    )
    .unwrap();
    let stats = counts(&ledger, "bg_chr");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["prg_operand_byte_reads"], 14);
    assert_eq!(stats["reads_from_prg_operands"], 7);
    assert_eq!(
        ledger.report(0).unwrap()["interval"]["verified_prg_operand_reads"],
        2
    );
    let word = &stats["examples"][0];
    for (lane, offset) in [("low", 2), ("high", 3)] {
        assert_eq!(word[lane]["prg_offset"], offset);
        assert_eq!(word[lane]["steps"][0]["addressing"], "immediate");
    }
    let old = replay(pair()).unwrap();
    assert!(counts(&old, "bg_chr")
        .get("prg_operand_byte_reads")
        .is_none());
    assert!(old.report(0).unwrap()["interval"]
        .get("verified_prg_operand_reads")
        .is_none());
}

#[test]
fn immediate_lanes_require_the_program_bank_pc_and_actual_cartridge_bytes() {
    let lo = operand(1, 2);
    let hi = operand(1, 3);
    for invalid in [
        Row {
            bus: lo.bus ^ 0x010000,
            ..lo
        },
        Row {
            bus: lo.bus + 1,
            ..lo
        },
        Row { bus: lo.bus, ..hi },
        Row { actor: 0, ..lo },
        Row {
            kind: Kind::WramWrite,
            ..lo
        },
        Row { opcode: 0x29, ..lo },
        Row { value: 0, ..lo },
    ] {
        assert!(observe_immediate([invalid]).is_err());
    }
    assert!(observe_immediate([hi]).is_err());
    assert!(observe_immediate([lo, lo]).is_err());
    assert!(observe_immediate([lo, Row { cpu: 2, ..hi }]).is_err());
    let mut rom = vec![0; 0x8000];
    rom[0x7fff] = 0x25;
    rom[0] = 0x96;
    let mut ledger = Ledger::new(&rom, Query::default(), IMMEDIATE_BLOCK);
    ledger.start_frame(0);
    let a = Row {
        owner: 0xc0fffe,
        bus: 0xc0ffff,
        offset: 0x7fff,
        ..lo
    };
    let b = Row {
        owner: a.owner,
        bus: 0xc00000,
        offset: 0,
        ordinal: 2,
        ..hi
    };
    assert!(Row { bus: 0xc10000, ..b }
        .check_profile(IMMEDIATE_BLOCK)
        .is_err());
    for row in [a, b] {
        ledger.observe(row).unwrap();
    }
}

#[test]
fn a_narrow_literal_cannot_claim_an_adjacent_identical_rom_byte() {
    let literal = operand(1, 1);
    let other = read(3, 1, 1);
    let [_, _, mut low, _] = pair();
    low.actor = 1;
    low.ordinal = 2;
    let ledger = observe_immediate(
        [literal, low, other, store(other)]
            .into_iter()
            .chain(vram())
            .chain([usage(Reader::ObjChr)]),
    )
    .unwrap();
    let stats = counts(&ledger, "obj_chr");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["prg_operand_byte_reads"], 7);
    assert_eq!(stats["reads_from_prg_operands"], 0);
    let word = &stats["examples"][0];
    assert_eq!(word["low"]["prg_offset"], 2);
    assert_eq!(word["high"]["prg_offset"], 1);
    assert!(word["high"]["steps"][0].get("addressing").is_none());
}

#[test]
fn widening_after_an_immediate_load_leaves_the_high_byte_unknown() {
    let [_, _, lo, hi] = pair();
    let ledger = observe_immediate(
        [
            operand(1, 1),
            preserved(2, 0xc2),
            Row {
                cpu: 3,
                master: 34,
                ..lo
            },
            Row {
                cpu: 3,
                master: 35,
                ..hi
            },
        ]
        .into_iter()
        .chain(vram())
        .chain([usage(Reader::ObjChr)]),
    )
    .unwrap();
    let stats = counts(&ledger, "obj_chr");
    assert_eq!(stats["one_byte_resolved"], 7);
    assert_eq!(stats["prg_operand_byte_reads"], 7);
    assert_eq!(stats["reads_from_prg_operands"], 0);
    assert!(stats["examples"][0]["high"]["prg_offset"].is_null());
}

#[test]
fn instruction_operands_fetched_from_wram_keep_the_actual_writer() {
    let source = Row {
        kind: Kind::Wram,
        owner: 0x7e00ff,
        bus: 0x7e0100,
        offset: 0x100,
        ordinal: 5,
        ..operand(3, 1)
    };
    let write = Row {
        ordinal: 6,
        ..store(read(3, 0, 1))
    };
    let replay_operand = |prefix: Vec<Row>| {
        observe_immediate(
            prefix
                .into_iter()
                .chain([source, write])
                .chain(vram().map(|row| Row {
                    ordinal: row.ordinal + 2,
                    owner: if row.dma() && row.kind == Kind::VramWrite {
                        row.owner + 2
                    } else {
                        row.owner
                    },
                    master: row.master + 20,
                    ..row
                }))
                .chain([Row {
                    ordinal: 11,
                    master: 120,
                    ..usage(Reader::BgChr)
                }]),
        )
    };
    let l = replay_operand(pair().to_vec()).unwrap();
    let stats = counts(&l, "bg_chr");
    assert_eq!(stats["both_via_wram"], 7);
    assert_eq!(stats["prg_operand_byte_reads"], 0);
    let low = &stats["examples"][0]["low"];
    assert_eq!(low["prg_offset"], 0);
    assert_eq!(low["steps"][2]["addressing"], "immediate");
    assert_eq!(
        l.report(0).unwrap()["interval"]["verified_prg_operand_reads"],
        0
    );
    let open = replay_operand(vec![]).unwrap();
    assert_eq!(
        counts(&open, "bg_chr")["unresolved_byte_reads"]["wram_before_window"],
        14
    );
    let mut wrong = pair().to_vec();
    wrong[0] = read(1, 1, 2);
    wrong[1] = read(1, 2, 3);
    wrong[2].value = 0x96;
    wrong[3].value = 0x25;
    assert!(replay_operand(wrong).is_err());
}

#[test]
fn index_steps_require_the_extended_profile_and_each_accumulator_lane() {
    let [lo, hi, ..] = pair();
    for opcode in [0xc8, 0x88, 0xe8, 0xca] {
        let marker = preserved(2, opcode);
        for legacy in [BLOCK, CPU_BLOCK, STACK_BLOCK] {
            assert!(marker.check_profile(legacy).is_err());
        }
        marker.check_profile(INDEX_BLOCK).unwrap();
        for value in [0x9624, 0x9725] {
            assert!(replay([lo, hi, Row { value, ..marker }]).is_err());
        }
    }
    for opcode in [0x1a, 0x3a, 0x98, 0x8a, 0x29] {
        assert!(preserved(2, opcode).check_profile(INDEX_BLOCK).is_err());
    }
}

#[test]
fn two_index_increments_and_a_bank_pull_can_bridge_a_wide_palette_copy() {
    let [lo, hi, low_store, high_store] = pair();
    let read_low = dma(8, 0x100, 0x2122, 0x25);
    let read_high = dma(10, 0x101, 0x2122, 0x96);
    let rows = [
        lo,
        hi,
        Row {
            ordinal: 3,
            ..preserved(2, 0xc8)
        },
        Row {
            ordinal: 4,
            ..preserved(3, 0xc8)
        },
        Row {
            ordinal: 5,
            ..preserved(4, 0xab)
        },
        Row {
            cpu: 5,
            ordinal: 6,
            master: 54,
            opcode: 0x9d,
            ..low_store
        },
        Row {
            cpu: 5,
            ordinal: 7,
            master: 58,
            opcode: 0x9d,
            ..high_store
        },
        read_low,
        transfer(read_low, u32::MAX, Kind::CgramLatch),
        read_high,
        Row {
            value: 0x1625,
            ..transfer(read_high, 0, Kind::CgramWrite)
        },
        Row {
            master: 110,
            value: 0x1625,
            ordinal: 12,
            ..usage(Reader::Palette)
        },
    ];
    for row in rows {
        row.check_profile(INDEX_BLOCK).unwrap();
    }
    let mut ledger = replay(rows[..3].iter().copied()).unwrap();
    ledger.compact();
    ledger.start_frame(2);
    for row in &rows[3..] {
        ledger.observe(Row { frame: 2, ..*row }).unwrap();
    }
    let stats = counts(&ledger, "palette");
    assert_eq!(stats["both_via_wram"], 7);
    let sample = &stats["examples"][0];
    for (i, lane) in ["low", "high"].iter().enumerate() {
        let byte = &sample[*lane];
        assert_eq!(byte["prg_offset"], i);
        for (n, opcode) in [0xc8, 0xc8, 0xab].into_iter().enumerate() {
            assert_eq!(byte["steps"][n + 1]["opcode"], opcode);
        }
    }
    for missing in 2..=4 {
        let gap = replay(rows.into_iter().filter(|r| r.cpu != missing)).unwrap();
        let stats = counts(&gap, "palette");
        assert_eq!(stats["both_via_wram"], 0);
        assert_eq!(stats["unresolved_byte_reads"]["no_adjacent_load"], 14);
    }
}

#[test]
fn stack_bridge_requires_the_latest_physical_push_and_pull_bytes() {
    let source = read(1, 0, 1);
    let bank = preserved(3, 0x8b);
    let bank_write = Row {
        value: 0,
        bus: 0x1fe2,
        offset: 0x1fe2,
        kind: Kind::WramWrite,
        ..bank
    };
    let push_hi = Row {
        opcode: 0x48,
        owner: 0x8869,
        cpu: 4,
        actor: 3,
        value: 0x96,
        bus: 0x1fe1,
        offset: 0x1fe1,
        ..bank_write
    };
    let push_lo = Row {
        actor: 2,
        bus: 0x1fe0,
        offset: 0x1fe0,
        value: 0x25,
        ..push_hi
    };
    let pull = |w: Row| Row {
        kind: Kind::Wram,
        opcode: 0x68,
        owner: 0x8b89,
        cpu: 30,
        ..w
    };
    let before = [
        source,
        preserved(2, 0xc2),
        bank,
        bank_write,
        push_hi,
        push_lo,
    ];
    let after = [
        pull(push_lo),
        pull(push_hi),
        preserved(31, 0x40),
        Row {
            cpu: 32,
            ..store(source)
        },
    ];
    for row in before.into_iter().chain(after) {
        row.check_profile(STACK_BLOCK).unwrap();
        row.check_profile(INDEX_BLOCK).unwrap();
    }
    for replace in [false, true] {
        let mut l = replay(before).unwrap();
        // The high byte was in B before the narrow load. Widening cannot resolve it.
        assert_eq!(
            l.memory("snesWorkRam").unwrap()[0x1fe1].unwrap().root,
            Origin::Unknown(Gap::NoAdjacentLoad)
        );
        if replace {
            l.observe(Row {
                actor: 0,
                cpu: 7,
                opcode: 0x8e,
                bus: 0x7e1fe0,
                ..push_lo
            })
            .unwrap();
        }
        l.compact();
        l.start_frame(28);
        for row in after {
            l.observe(row).unwrap();
        }
        let low = l.memory("snesWorkRam").unwrap()[0x100].unwrap();
        assert_eq!(low.value, 0x25);
        assert_eq!(low.copies, 2);
        assert_eq!(
            low.root,
            if replace {
                Origin::Unknown(Gap::UntrackedWriter)
            } else {
                Origin::Direct(0)
            }
        );
    }
    assert!(replay([push_lo, push_hi]).is_err());
    assert!(replay([
        push_hi,
        Row {
            bus: 0x1fdf,
            offset: 0x1fdf,
            ..push_lo
        }
    ])
    .is_err());
    assert!(replay(before.into_iter().chain([Row {
        value: 1,
        ..pull(push_lo)
    }]))
    .is_err());
    assert!(replay([bank, bank_write, bank_write]).is_err());
    for row in [push_lo, push_hi, pull(push_lo), bank, preserved(31, 0x40)] {
        assert!(row.check_profile(CPU_BLOCK).is_err());
        assert!(row.check_profile(BLOCK).is_err());
    }
    let old_push = Row {
        actor: 0,
        ..push_hi
    };
    assert!(old_push.check_profile(STACK_BLOCK).is_err());
    old_push.check_profile(CPU_BLOCK).unwrap();
    assert!(Row {
        bus: 0x7e1fe0,
        ..pull(push_lo)
    }
    .check_profile(STACK_BLOCK)
    .is_err());
    // A Mode 7 x coordinate is unrelated to an opcode.
    Row {
        opcode: 0x68,
        ..usage(Reader::Mode7Map)
    }
    .check_profile(BLOCK)
    .unwrap();
}

#[test]
fn mode7_tracks_only_the_sampled_lane_and_preserves_the_other_version() {
    let mut ledger = replay(pair().into_iter().chain(vram())).unwrap();
    let map = Row {
        value: 0x25,
        opcode: 238,
        ..usage(Reader::Mode7Map)
    };
    let pixel = Row {
        offset: 1,
        value: 0x96,
        opcode: 39,
        ..usage(Reader::Mode7Chr)
    };
    ledger.observe(map).unwrap();
    ledger.observe(pixel).unwrap();
    ledger.observe(usage(Reader::ObjChr)).unwrap();
    ledger.compact();
    ledger
        .observe(Row {
            opcode: 0x8e,
            owner: 0x8109,
            cpu: 8,
            actor: 0,
            ..vram()[1]
        })
        .unwrap();
    ledger.observe(map).unwrap();
    ledger.observe(usage(Reader::ObjChr)).unwrap();
    assert!(ledger.observe(pixel).is_err());
    let m = counts(&ledger, "mode7_map");
    assert_eq!(m["via_wram"], 7);
    assert_eq!(m["unresolved"], 7);
    assert_eq!(m["first_uses"], 2);
    assert_eq!(m["distinct_prg_offsets"], 1);
    assert_eq!(m["examples"][0]["byte"]["prg_offset"], 0);
    let chr = counts(&ledger, "mode7_chr");
    assert_eq!(chr["read_width_bytes"], 1);
    assert_eq!(chr["first_uses"], 1);
    assert_eq!(chr["examples"][0]["byte"]["prg_offset"], 1);
    assert_eq!(chr["examples"][0]["first_use"]["pixel_x"], 39);
    assert!(chr["examples"][0].get("low").is_none());
    assert_eq!(counts(&ledger, "obj_chr")["one_byte_resolved"], 7);
}

#[test]
fn single_byte_evidence_does_not_infer_the_adjacent_vram_byte() {
    let pixel = Row {
        offset: 1,
        value: 9,
        ..usage(Reader::Mode7Chr)
    };
    let mut ledger = replay([pixel]).unwrap();
    assert!(ledger.memory("snesVideoRam").unwrap()[0].is_none());
    assert_eq!(counts(&ledger, "mode7_chr")["unresolved"], 7);
    ledger
        .observe(Row {
            value: 0x0925,
            ..usage(Reader::BgChr)
        })
        .unwrap();
    for row in [
        Row { offset: 0, ..pixel },
        Row {
            offset: 0x8001,
            ..pixel
        },
        Row {
            value: 256,
            ..pixel
        },
        Row {
            bus: 2 << 16,
            ..pixel
        },
        Row {
            kind: Kind::Use(Reader::Mode7Map),
            ..pixel
        },
    ] {
        assert!(replay([row]).is_err());
    }
    for (reader, address, ok) in [
        (Reader::Mode7Map, 0x7ffe, true),
        (Reader::Mode7Map, 0x8000, false),
        (Reader::Mode7Chr, 0x7fff, true),
        (Reader::Mode7Chr, 0, false),
        (Reader::BgHOffset, 0xfffe, true),
        (Reader::BgVOffset, 0xffff, false),
    ] {
        assert_eq!(
            Query {
                reader: Some(reader),
                address: Some(address),
                ..Query::default()
            }
            .validate(1, 3)
            .is_ok(),
            ok
        );
    }
}

#[test]
fn horizontal_and_vertical_offset_fetches_are_separate_bg3_words() {
    let mut ledger = replay(pair().into_iter().chain(vram())).unwrap();
    for (r, key) in [
        (Reader::BgHOffset, "bg_h_offset"),
        (Reader::BgVOffset, "bg_v_offset"),
    ] {
        assert!(replay([usage(r)]).is_err());
        ledger
            .observe(Row {
                bus: 2 << 16,
                ..usage(r)
            })
            .unwrap();
        assert_eq!(counts(&ledger, key)["both_via_wram"], 7);
    }
    assert_eq!(counts(&ledger, "bg_map")["reads"], 0);
}

#[test]
fn compaction_keeps_pending_lanes_dma_latches_and_older_examples() {
    let mut l = replay(
        pair()
            .into_iter()
            .chain(vram())
            .chain([usage(Reader::ObjChr)]),
    )
    .unwrap();
    let original = counts(&l, "obj_chr");
    let [a, b, c, d] = pair().map(|r| Row {
        cpu: r.cpu + 6,
        ..r
    });
    for row in [a, b, c, d] {
        l.observe(row).unwrap();
        l.compact();
    }
    let lo = Row {
        cpu: 9,
        ..dma(15, 0x100, 0x2122, 0x25)
    };
    let hi = Row {
        cpu: 9,
        ..dma(17, 0x101, 0x2122, 0x96)
    };
    for row in [
        lo,
        transfer(lo, u32::MAX, Kind::CgramLatch),
        hi,
        Row {
            value: 0x1625,
            ..transfer(hi, 0, Kind::CgramWrite)
        },
        Row {
            value: 0x1625,
            ..usage(Reader::Palette)
        },
    ] {
        l.observe(row).unwrap();
        l.compact();
    }
    assert_eq!(counts(&l, "obj_chr"), original);
    let p = counts(&l, "palette");
    assert_eq!(p["both_via_wram"], 7);
    assert_eq!(p["examples"][0]["low"]["steps"][0]["dispatch_ordinal"], 6);
    l.compact();
    assert_eq!(counts(&l, "palette"), p);
}

#[test]
fn long_overlapping_copy_keeps_exact_root_and_tail_after_repeated_seams() {
    fn run(compact: bool) -> Value {
        let mut l = replay(pair()).unwrap();
        for i in 0..105 {
            let r = Row {
                ordinal: 5 + i * 2,
                kind: Kind::Wram,
                opcode: 0x54,
                offset: 0x100,
                bus: 0x7e0100,
                ..read(3 + u64::from(i), 0, 1)
            };
            l.observe(r).unwrap();
            l.observe(Row {
                ordinal: r.ordinal + 1,
                kind: Kind::WramWrite,
                ..r
            })
            .unwrap();
            if compact && i % 20 == 0 {
                l.compact();
            }
        }
        for row in vram() {
            l.observe(Row {
                cpu: 109,
                ordinal: row.ordinal + 210,
                owner: if row.kind == Kind::VramWrite {
                    row.owner + 210
                } else {
                    row.owner
                },
                ..row
            })
            .unwrap();
        }
        l.observe(usage(Reader::ObjChr)).unwrap();
        if compact {
            l.compact();
        }
        counts(&l, "obj_chr")
    }
    let expected = run(false);
    assert_eq!(expected["max_resolved_wram_writes"], 106);
    assert_eq!(run(true), expected);
}

#[path = "snes_ppu_lineage/sram_tests.rs"]
mod save_ram;

#[path = "snes_ppu_lineage/alu_tests.rs"]
mod arithmetic;

#[test]
fn earlier_ppu_snapshot_checks_prewrite_reads_without_establishing_a_writer() {
    let mut ledger = replay([]).unwrap();
    ledger.remember_initial("snesVideoRam", 0, &ROM).unwrap();
    ledger
        .remember_initial("snesCgRam", 0, &[0x11, 0x22])
        .unwrap();
    ledger.compact();
    ledger.observe(usage(Reader::BgChr)).unwrap();
    ledger
        .observe(Row {
            value: 0x2211,
            ..usage(Reader::Palette)
        })
        .unwrap();
    ledger
        .observe(Row {
            value: 0x96,
            offset: 1,
            ..usage(Reader::Mode7Chr)
        })
        .unwrap();
    let stats = counts(&ledger, "bg_chr");
    assert_eq!(stats["unresolved_byte_reads"]["ppu_before_window"], 14);
    assert_eq!(stats["both_direct"], 0);
    assert_eq!(
        json!(ledger.initial),
        json!({"reads":21, "whole_reads":21, "byte_reads":35})
    );
}

#[test]
fn earlier_ppu_snapshot_rejects_unwritten_changes_and_invalid_ranges() {
    let mut ledger = replay([]).unwrap();
    ledger.remember_initial("snesVideoRam", 1, &[0x95]).unwrap();
    ledger.remember_initial("snesVideoRam", 1, &[0x95]).unwrap();
    assert!(ledger.remember_initial("snesVideoRam", 1, &[0x96]).is_err());
    assert!(ledger.remember_initial("snesCgRam", 511, &[0, 0]).is_err());
    assert!(ledger
        .remember_initial("snesVideoRam", usize::MAX, &ROM)
        .is_err());
    assert!(ledger.observe(usage(Reader::BgMap)).is_err());
}

#[test]
fn later_ppu_snapshot_cannot_retroactively_qualify_a_renderer_value() {
    let mut ledger = replay([usage(Reader::BgChr)]).unwrap();
    ledger.remember_initial("snesVideoRam", 0, &ROM).unwrap();
    ledger.start_frame(6);
    ledger
        .observe(Row {
            frame: 2,
            ..usage(Reader::BgMap)
        })
        .unwrap();
    assert_eq!(json!(ledger.initial)["reads"], 0);
}

#[test]
fn earlier_ppu_snapshot_stops_at_each_physical_write_even_when_bits_match() {
    for low in [0x25, 0x22] {
        let mut ledger = replay(pair()).unwrap();
        ledger
            .remember_initial("snesVideoRam", 0, &[low, 0x96])
            .unwrap();
        for row in &vram()[..2] {
            ledger.observe(*row).unwrap();
        }
        ledger.observe(usage(Reader::BgChr)).unwrap();
        let stats = counts(&ledger, "bg_chr");
        assert_eq!(stats["unresolved_byte_reads"]["ppu_before_window"], 7);
        assert_eq!(stats["one_byte_resolved"], 7);
        assert_eq!(
            json!(ledger.initial),
            json!({"reads":7, "whole_reads":0, "byte_reads":7})
        );
    }
}

#[path = "snes_ppu_lineage/power_tests.rs"]
mod power_on;
