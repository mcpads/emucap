use super::*;

fn position() -> Position {
    Position {
        alu_begins: Some(0),
        alu_reads: Some(0),
        alu_ends: Some(0),
        ..save_ram::position()
    }
}

fn opened(rom: &[u8], query: Query) -> Ledger<'_> {
    let mut ledger = Ledger::new(rom, query, ALU_BLOCK);
    ledger
        .check_fence(
            &save_ram::mapping(0x7fb0, 8192, save_ram::LO_8K),
            position(),
        )
        .unwrap();
    ledger.start_frame(0);
    ledger
}

fn begin(cpu: u64, opcode: u8, a: u16, ps: u32) -> Row {
    let pc = 0x808000;
    Row {
        cpu,
        master: cpu * 10,
        bus: pc,
        owner: pc,
        opcode,
        offset: ps,
        value: a,
        actor: 0,
        kind: Kind::AluBegin,
        ..read(cpu, 0, 1)
    }
}

fn end(r: Row, a: u16, ps: u32) -> Row {
    Row {
        kind: Kind::AluEnd,
        master: r.master + 8,
        offset: ps,
        value: a,
        ..r
    }
}

fn data(r: Row, kind: Kind, actor: u8, bus: u32, offset: u32, value: u16) -> Row {
    Row {
        kind,
        master: r.master + u64::from(actor),
        actor,
        bus,
        offset,
        value,
        ..r
    }
}

fn load(cpu: u64) -> [Row; 2] {
    let start = begin(cpu, 0xad, 0, 0x20);
    [start, data(start, Kind::Rom, 1, 0x808000, 0, 0x25)]
}

fn output(cpu: u64, a: u16, ps: u32) -> [Row; 3] {
    let start = begin(cpu, 0x8d, a, ps);
    [
        start,
        data(start, Kind::VramWrite, 1, 0x2118, 0, a & 0xff),
        Row {
            cpu,
            master: start.master + 9,
            value: a & 255,
            ..usage(Reader::Mode7Map)
        },
    ]
}

fn feed(ledger: &mut Ledger<'_>, rows: impl IntoIterator<Item = Row>) -> Result<()> {
    for (i, row) in rows.into_iter().enumerate() {
        ledger.observe(Row {
            ordinal: i as u32 + 1,
            ..row
        })?;
    }
    Ok(())
}

fn ora() -> Vec<Row> {
    let shift = begin(2, 0x0a, 0x25, 0x20);
    let or = begin(3, 0x09, 0x4a, 0x20);
    let mut rows = load(1).to_vec();
    rows.extend([
        shift,
        end(shift, 0x4a, 0x20),
        or,
        data(or, Kind::AluRom, 1, 0x808001, 1, 0x96),
        end(or, 0xde, 0xa0),
    ]);
    rows.extend(output(4, 0xde, 0xa0));
    rows
}

#[test]
fn computed_results_are_disjoint_from_copies_and_keep_both_actual_services_across_seams() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let query = Query {
        require_computed: true,
        ..Query::default()
    };
    let run = |compact: bool| {
        let mut ledger = opened(&rom, query);
        for (i, r) in ora().into_iter().enumerate() {
            ledger
                .observe(Row {
                    ordinal: i as u32 + 1,
                    ..r
                })
                .unwrap();
            if compact {
                ledger.compact();
            }
        }
        ledger.report(512).unwrap()
    };
    let result = run(false);
    assert_eq!(result, run(true));
    let stats = &result["readers"]["mode7_map"];
    assert_eq!(stats["computed"], 7);
    assert_eq!(stats["computed_byte_reads"], 7);
    assert_eq!(stats["direct"], 0);
    assert_eq!(stats["via_wram"], 0);
    assert_eq!(stats["unresolved_byte_reads"], json!({}));
    assert_eq!(result["selected_computed_reads"], 7);
    let byte = &stats["examples"][0]["byte"];
    assert_eq!(byte["prg_offset"], Value::Null);
    assert_eq!(byte["unresolved"], Value::Null);
    let calc = &byte["calculation"];
    assert_eq!(calc["operations"], json!(["ora_immediate", "asl_a"]));
    assert_eq!(calc["last_operation"]["result"], 0xde);
    assert_eq!(calc["prg_inputs"][0]["example_service"]["ordinal"], 2);
    assert_eq!(calc["prg_inputs"][1]["example_service"]["ordinal"], 6);
    assert_eq!(calc["prg_inputs"][1]["file_offset"], 513);
    assert_eq!(calc["depth"], 2);
    assert!(index_ledger(query).report(0).is_err());
    for conflict in [
        Query {
            require_wram: true,
            ..query
        },
        Query {
            require_sram: true,
            ..query
        },
        Query {
            example_gap: Some(Gap::OtherRead),
            ..query
        },
    ] {
        assert!(conflict.validate(1, 10).is_err());
    }
}

#[test]
fn dispatch_operand_and_retirement_are_independently_required() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let bad = |rows: Vec<Row>| feed(&mut opened(&rom, Query::default()), rows).is_err();
    for index in [0, 1, 3, 5, 6, 7] {
        let mut rows = ora();
        rows.remove(index);
        assert!(bad(rows), "missing {index}");
    }
    for (index, change) in [
        (0, (|r: &mut Row| r.actor = 2) as fn(&mut Row)),
        (2, |r| r.value ^= 1),
        (2, |r| r.opcode = 0x6a),
        (3, |r| r.offset ^= 1),
        (3, |r| r.value += 1),
        (3, |r| r.owner += 1),
        (5, |r| r.bus += 1),
        (5, |r| r.offset = 3),
        (5, |r| r.actor = 2),
        (5, |r| r.owner ^= 1),
        (5, |r| r.value ^= 1),
        (6, |r| r.offset ^= 0x80),
        (7, |r| r.offset &= !0x20),
        (8, |r| r.value -= 1),
    ] {
        let mut rows = ora();
        change(&mut rows[index]);
        assert!(bad(rows), "changed {index}");
    }
    for index in [0, 1, 2, 3, 4, 5, 6, 7, 8] {
        let mut rows = ora();
        rows.insert(index, rows[index]);
        assert!(bad(rows), "duplicate {index}");
    }
}

#[test]
fn unsupported_dispatch_and_unobserved_carry_never_recover_from_equal_bits() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for op in [0x0a, 0x2a] {
        let start = if op == 0x0a { 3 } else { 2 };
        let shift = begin(start, op, 0x25, 0x20);
        let mut rows = load(1).to_vec();
        rows.extend([shift, end(shift, 0x4a, 0x20)]);
        rows.extend(output(start + 1, 0x4a, 0x20));
        let mut ledger = opened(&rom, Query::default());
        feed(&mut ledger, rows.clone()).unwrap();
        let stats = counts(&ledger, "mode7_map");
        assert_eq!(stats["computed"], 0);
        assert_eq!(stats["unresolved_byte_reads"]["no_adjacent_load"], 7);
        let mut strict = opened(
            &rom,
            Query {
                require_computed: true,
                ..Query::default()
            },
        );
        feed(&mut strict, rows).unwrap();
        assert!(strict.report(0).is_err());
    }
}

#[test]
fn nonzero_mask_does_not_prove_unknown_a_and_a_narrow_load_preserves_only_b() {
    let mut rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    rom[1] = 0xff;
    rom[2] = 0;
    let mask = begin(1, 0x29, 0x9634, 0);
    let narrow = begin(3, 0xad, 0x34, 0x20);
    let store = begin(5, 0x8d, 0x25, 0);
    let rows = [
        mask,
        data(mask, Kind::AluRom, 2, 0x808001, 1, 255),
        data(mask, Kind::AluRom, 3, 0x808002, 2, 0),
        end(mask, 0x34, 0),
        begin(2, 0xe2, 0x34, 0),
        narrow,
        data(narrow, Kind::Rom, 1, 0x808000, 0, 0x25),
        begin(4, 0xc2, 0x25, 0x20),
        store,
        data(store, Kind::WramWrite, 2, 0x100, 0x100, 0x25),
        data(store, Kind::WramWrite, 3, 0x101, 0x101, 0),
    ];
    let mut ledger = opened(&rom, Query::default());
    feed(&mut ledger, rows).unwrap();
    let wram = ledger.memory("snesWorkRam").unwrap();
    assert_eq!(wram[0x100].unwrap().root, Origin::Direct(0));
    assert!(matches!(wram[0x101].unwrap().root, Origin::Computed(_)));
    let store = begin(2, 0x8d, 0x34, 0);
    let mut missing = opened(&rom, Query::default());
    feed(
        &mut missing,
        rows[..4]
            .iter()
            .copied()
            .chain([store, data(store, Kind::WramWrite, 2, 0x100, 0x100, 0x34)]),
    )
    .unwrap();
    assert_eq!(
        missing.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Unknown(Gap::NoAdjacentLoad)
    );
}

// LDA $8000, STA $0100, ASL A, ROL $0100, ORA $0100, STA $0102.
// The top bit of the first A must reach bit zero of the RMW destination.
fn rotate() -> Vec<Row> {
    let lda = begin(1, 0xad, 0, 0);
    let sta = begin(2, 0x8d, 0x9625, 0x80);
    let asl = begin(3, 0x0a, 0x9625, 0x80);
    let rol = begin(4, 0x2e, 0x2c4a, 1);
    let or = begin(5, 0x0d, 0x2c4a, 1);
    let store = begin(6, 0x8d, 0x2c4b, 1);
    vec![
        lda,
        data(lda, Kind::Rom, 2, 0x808000, 0, 0x25),
        data(lda, Kind::Rom, 3, 0x808001, 1, 0x96),
        sta,
        data(sta, Kind::WramWrite, 2, 0x100, 0x100, 0x25),
        data(sta, Kind::WramWrite, 3, 0x101, 0x101, 0x96),
        asl,
        end(asl, 0x2c4a, 1),
        rol,
        data(rol, Kind::AluWram, 2, 0x100, 0x100, 0x25),
        data(rol, Kind::AluWram, 3, 0x101, 0x101, 0x96),
        Row {
            master: 45,
            ..data(rol, Kind::WramWrite, 0, 0x101, 0x101, 0x2c)
        },
        Row {
            master: 46,
            ..data(rol, Kind::WramWrite, 0, 0x100, 0x100, 0x4b)
        },
        Row {
            bus: 0x100,
            ..end(rol, 0x2c4a, 1)
        },
        or,
        data(or, Kind::AluWram, 2, 0x100, 0x100, 0x4b),
        data(or, Kind::AluWram, 3, 0x101, 0x101, 0x2c),
        Row {
            bus: 0x100,
            ..end(or, 0x2c4b, 1)
        },
        store,
        data(store, Kind::WramWrite, 2, 0x102, 0x102, 0x4b),
        data(store, Kind::WramWrite, 3, 0x103, 0x103, 0x2c),
    ]
}

#[test]
fn wide_rotation_requires_true_carry_prior_memory_and_both_commits_in_reverse_order() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let run = |rows: Vec<Row>| -> Result<()> {
        let mut ledger = opened(&rom, Query::default());
        for (i, row) in rows.into_iter().enumerate() {
            ledger.observe(Row {
                ordinal: i as u32 + 1,
                ..row
            })?;
            ledger.compact();
        }
        ledger.report(0)?;
        for addr in [0x100, 0x101, 0x102, 0x103] {
            assert!(matches!(
                ledger.memory("snesWorkRam").unwrap()[addr].unwrap().root,
                Origin::Computed(_)
            ));
        }
        Ok(())
    };
    run(rotate()).unwrap();
    for i in [9, 10, 11, 12, 13, 15, 16, 17] {
        let mut rows = rotate();
        rows.remove(i);
        assert!(run(rows).is_err(), "removed {i}");
    }
    for i in [8, 9, 10, 11, 12, 13, 15, 16, 17] {
        let mut rows = rotate();
        if i == 8 {
            rows[i].offset ^= 1;
        } else {
            rows[i].value ^= 1;
        }
        assert!(run(rows).is_err(), "altered {i}");
    }
    let mut rows = rotate();
    rows.swap(11, 12);
    assert!(run(rows).is_err());
    let mut rows = rotate();
    rows[17].bus += 1;
    assert!(run(rows).is_err());
    let mut ledger = opened(&rom, Query::default());
    feed(&mut ledger, rotate().into_iter().take(13)).unwrap();
    assert!(ledger.report(0).is_err());
}

#[test]
fn same_value_dummy_write_is_not_the_result_of_a_memory_decrement() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let lda = begin(1, 0xad, 0, 0x130);
    let sta = begin(2, 0x8d, 0x25, 0x130);
    let dec = begin(3, 0xce, 0x25, 0x130);
    let rows = [
        lda,
        data(lda, Kind::Rom, 1, 0x808000, 0, 0x25),
        sta,
        data(sta, Kind::WramWrite, 1, 0x100, 0x100, 0x25),
        dec,
        data(dec, Kind::AluWram, 1, 0x100, 0x100, 0x25),
        Row {
            master: 33,
            ..data(dec, Kind::WramWrite, 0, 0x100, 0x100, 0x25)
        },
        Row {
            master: 34,
            ..data(dec, Kind::WramWrite, 0, 0x100, 0x100, 0x24)
        },
        Row {
            bus: 0x100,
            ..end(dec, 0x25, 0x130)
        },
    ];
    let mut ledger = opened(&rom, Query::default());
    feed(&mut ledger, rows[..7].iter().copied()).unwrap();
    assert_eq!(
        ledger.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Unknown(Gap::UntrackedWriter)
    );
    ledger.compact();
    feed(&mut ledger, rows[7..].iter().copied()).unwrap();
    assert!(matches!(
        ledger.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Computed(_)
    ));
    let mut bad = rows.to_vec();
    bad.remove(6);
    assert!(feed(&mut opened(&rom, Query::default()), bad).is_err());
}

#[test]
fn adc_requires_a_known_carry_and_never_launders_decimal_or_unknown_inputs() {
    let mut rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    rom[1] = 1;
    for (cleared, decimal, computed) in [(true, false, 7), (false, false, 0), (true, true, 0)] {
        let ps = if decimal { 0x28 } else { 0x20 };
        let mut rows = load(1).to_vec();
        rows[0].offset = ps;
        if cleared {
            rows.extend([
                begin(2, 0x18, 0x25, ps),
                end(begin(2, 0x18, 0x25, ps), 0x25, ps),
            ]);
        }
        let adc = begin(if cleared { 3 } else { 2 }, 0x69, 0x25, ps);
        rows.extend([
            adc,
            data(adc, Kind::AluRom, 1, 0x808001, 1, 1),
            end(adc, 0x26, ps),
        ]);
        rows.extend(output(adc.cpu + 1, 0x26, ps));
        let mut ledger = opened(&rom, Query::default());
        feed(&mut ledger, rows).unwrap();
        assert_eq!(counts(&ledger, "mode7_map")["computed"], computed);
    }
}

#[test]
fn counters_are_profile_specific_and_never_wrap() {
    let mut pos = position();
    for k in 19..=24 {
        let mut raw = [0; WIDTH];
        raw[30] = k;
        let row = Row::decode(&raw, 1, &mut pos).unwrap();
        row.check_profile(ALU_BLOCK).unwrap();
        assert!(row.check_profile(SRAM_BLOCK).is_err());
        assert!(Row::decode(&raw, 1, &mut save_ram::position()).is_err());
    }
    assert_eq!(
        (pos.alu_begins, pos.alu_ends, pos.alu_reads),
        (Some(1), Some(1), Some(4))
    );
    assert_eq!(pos.sram_reads, Some(0));
    let mut raw = [0; WIDTH];
    raw[30] = 21;
    pos.alu_reads = Some(u64::MAX);
    assert!(Row::decode(&raw, 1, &mut pos).is_err());
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let mut ledger = opened(&rom, Query::default());
    assert!(ledger
        .check_fence(&Value::Null, save_ram::position())
        .is_err());
}

#[test]
fn overflowing_a_support_set_drops_the_result_instead_of_keeping_partial_evidence() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for (n, computed) in [(7, 7), (8, 0)] {
        let mut ledger = opened(&rom, Query::default());
        let mut rows = load(1).to_vec();
        for i in 0..n {
            let mut op = begin(2 + u64::from(i), 0x09, 0x25, 0x20);
            op.owner += 3 + i;
            op.bus = op.owner;
            rows.extend([
                op,
                data(op, Kind::AluRom, 1, op.bus + 1, 4 + i, 0),
                end(op, 0x25, 0x20),
            ]);
        }
        rows.extend(output(2 + u64::from(n), 0x25, 0x20));
        feed(&mut ledger, rows).unwrap();
        ledger.compact();
        assert_eq!(counts(&ledger, "mode7_map")["computed"], computed);
    }
}

#[test]
fn verified_store_zero_can_seed_arithmetic_but_is_never_a_cartridge_offset() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for op in [0x9e, 0x8e] {
        let mut ledger = opened(&rom, Query::default());
        let zero = data(begin(1, op, 0, 0x20), Kind::WramWrite, 0, 0x100, 0x100, 0);
        let lda = begin(2, 0xad, 0, 0x20);
        let inc = begin(3, 0x1a, 0, 0x22);
        let mut rows = vec![
            zero,
            lda,
            data(lda, Kind::Wram, 1, 0x100, 0x100, 0),
            inc,
            end(inc, 1, 0x20),
        ];
        rows.extend(output(4, 1, 0x20));
        feed(&mut ledger, rows).unwrap();
        ledger.compact();
        let stats = counts(&ledger, "mode7_map");
        assert_eq!(stats["direct"], 0);
        assert_eq!(stats["reads_from_stz"], 0);
        let expected = if op == 0x9e { 7 } else { 0 };
        for key in ["computed", "computed_with_stz", "computed_without_prg"] {
            assert_eq!(stats[key], expected);
        }
        let path = &stats["examples"][0]["byte"];
        assert!(path["prg_offset"].is_null());
        if op == 0x9e {
            assert_eq!(path["calculation"]["prg_inputs"], json!([]));
            assert_eq!(path["calculation"]["store_zero_example"]["opcode"], 0x9e);
        } else {
            assert!(path.get("calculation").is_none());
        }
    }
}

#[test]
fn indexed_rotation_and_branch_are_scoped_to_their_block() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let mut ledger = Ledger::new(&rom, Query::default(), INDEXED_ALU_BLOCK);
    ledger
        .check_fence(
            &save_ram::mapping(0x7fb0, 8192, save_ram::LO_8K),
            position(),
        )
        .unwrap();
    ledger.start_frame(0);
    let mut rows = rotate();
    for row in &mut rows {
        if row.opcode == 0x2e || row.opcode == 0x0d {
            row.opcode += 0x10;
            if row.kind != Kind::WramWrite {
                assert!(row.check_profile(ALU_BLOCK).is_err());
            }
        }
    }
    feed(&mut ledger, rows).unwrap();
    assert!(matches!(
        ledger.memory("snesWorkRam").unwrap()[0x102].unwrap().root,
        Origin::Computed(_)
    ));
    let branch = begin(7, 0x80, 0x2c4b, 1);
    assert!(branch.check_profile(ALU_BLOCK).is_err());
    ledger.observe(branch).unwrap();
    let mut old = opened(&rom, Query::default());
    old.observe(data(
        begin(1, 0xfe, 0, 0x20),
        Kind::WramWrite,
        0,
        0x100,
        0x100,
        0,
    ))
    .unwrap();
    assert_eq!(
        old.memory("snesWorkRam").unwrap()[0x100].unwrap().root,
        Origin::Unknown(Gap::UntrackedWriter)
    );
}

#[test]
fn reverse_lookup_tracks_both_inputs_of_a_calculated_renderer_byte() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let query = Query {
        pixel_prg_offsets: [1, 2, 0].as_slice().try_into().unwrap(),
        ..Query::default()
    };
    let mut ledger = opened(&rom, query);
    ledger.pixels = Some(Box::new(pixels::Replay::new(&query, PIXEL_BLOCK)));
    feed(&mut ledger, ora()).unwrap();
    // Offsets 0 and 2 have the same byte. Only the first participated in the OR.
    assert_eq!(ledger.pixels.unwrap().last_match_masks(), [0b101, 0]);
}
