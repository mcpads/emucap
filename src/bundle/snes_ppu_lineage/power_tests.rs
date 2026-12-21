use super::*;

fn position() -> Position {
    Position {
        epoch: 2,
        alu_begins: Some(0),
        alu_ends: Some(0),
        alu_reads: Some(0),
        ..save_ram::position()
    }
}

// Independently generated integer-seeded MT19937 vectors. "high" means
// draw 0 supplies the upper half of each little-endian u64.
fn power_fence(high: bool) -> Value {
    let mut p = save_ram::mapping(0x7fb0, 8192, save_ram::LO_8K);
    let (video, raw, cg) = if high {
        (
            "6598dd07bdeacee00ffa4c501eb1ad0e3338952d2c2c90554dd7dc9aad714e4c",
            "d7cb01a46a20bc651567530bdc0f545441499261124e3e4436c1a57f47ecd8e9",
            "90820442620bfcbf441807002a59b6a795c44b0f422b54e004ad4393040247bb",
        )
    } else {
        (
            "25aba0c047f6882e3359642a4b8087e4bc8338bbfb614ac945b335711e25045a",
            "6e1f01597c7e47e0cae22ff4622a70ed1974936542ba2a3638c469eb5e93e2dc",
            "b484f9e9344e0a31b0cfa25588ef58618ad88b937a7c86e9f61dee598011e283",
        )
    };
    p["power_seed"] = json!(1162696003);
    p["power_draw_start"] = json!(51232);
    p["power_draw_vram_end"] = json!(67616);
    p["power_draw_cgram_end"] = json!(67744);
    p["power_vram_sha256"] = json!(video);
    p["power_cgram_raw_sha256"] = json!(raw);
    p["power_cgram_sha256"] = json!(cg);
    p["power_commits"] = json!(0);
    p["power_resets"] = json!(1);
    p["power_host_writes"] = json!(0);
    p
}

fn open(rom: &[u8], query: Query, origin: RecordingOrigin, high: bool) -> Ledger<'_> {
    let mut ledger = Ledger::new(rom, query, POWER_BLOCK);
    ledger.power.start(origin);
    ledger.check_fence(&power_fence(high), position()).unwrap();
    ledger.start_frame(0);
    ledger
}

#[test]
fn both_engine_orders_identify_each_draw_and_the_cgram_mask() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for (high, video, palette, draw, raw) in [
        (true, 0x8bda, 0x7b90, 51233, 0xfb),
        (false, 0xfe85, 0x25ec, 51232, 0x25),
    ] {
        let mut l = open(
            &rom,
            Query {
                require_power_on: true,
                ..Query::default()
            },
            RecordingOrigin::ResetRelease,
            high,
        );
        l.observe(Row {
            value: video,
            ..usage(Reader::BgMap)
        })
        .unwrap();
        l.observe(Row {
            offset: 2,
            value: palette,
            ..usage(Reader::Palette)
        })
        .unwrap();
        l.compact();
        let r = l.report(0).unwrap();
        assert_eq!(r["selected_power_on_reads"], 14);
        let bg = &r["readers"]["bg_map"];
        let lo = &bg["examples"][0]["low"];
        assert_eq!(lo["power_on"]["draw_index"], draw);
        assert_eq!(lo["power_on"]["byte_in_draw"], 0);
        assert_eq!(lo["power_on"]["mask"], 255);
        assert!(lo["prg_offset"].is_null() && lo["unresolved"].is_null());
        assert_eq!(bg["power_on_byte_reads"], 14);
        assert_eq!(bg["both_direct"], 0);
        assert_eq!(bg["computed"], 0);
        assert_eq!(bg["unresolved_byte_reads"], json!({}));
        let hi = &r["readers"]["palette"]["examples"][0]["high"];
        assert_eq!(hi["power_on"]["draw_index"], draw + 16384);
        assert_eq!(hi["power_on"]["byte_in_draw"], 3);
        assert_eq!(hi["power_on"]["mask"], 127);
        assert_eq!(hi["power_on"]["raw_byte"], raw);
        assert_eq!(hi["value"], raw & 127);
        assert_eq!(json!(l.initial)["reads"], 0);
    }
}

#[test]
fn equal_dma_commit_replaces_just_the_low_lane_even_across_a_seam() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let mut l = open(&rom, Query::default(), RecordingOrigin::ResetRelease, true);
    let original = Row {
        offset: 180,
        value: 0xd625,
        ..usage(Reader::BgChr)
    };
    l.observe(original).unwrap();
    let read = Row {
        bus: 0x808000,
        kind: Kind::Rom,
        ..dma(10, 0, 0x2118, 0x25)
    };
    l.observe(read).unwrap();
    l.observe(transfer(read, 180, Kind::VramWrite)).unwrap();
    l.compact();
    l.start_frame(6);
    l.observe(Row {
        frame: 2,
        ordinal: 12,
        master: 140,
        ..original
    })
    .unwrap();
    l.observe(Row {
        frame: 2,
        offset: 180,
        value: 0x25,
        ..usage(Reader::Mode7Map)
    })
    .unwrap();
    l.observe(Row {
        frame: 2,
        offset: 181,
        value: 0xd6,
        ..usage(Reader::Mode7Chr)
    })
    .unwrap();
    let stats = counts(&l, "bg_chr");
    assert_eq!(stats["reads"], 14);
    assert_eq!(stats["power_on"], 7);
    assert_eq!(stats["mixed_power_on"], 7);
    assert_eq!(stats["power_on_byte_reads"], 21);
    assert_eq!(counts(&l, "mode7_map")["direct"], 7);
    assert_eq!(counts(&l, "mode7_chr")["power_on"], 7);
    assert_eq!(l.report(0).unwrap()["selected_power_on_reads"], 14);
}

#[test]
fn standalone_later_windows_do_not_inherit_the_initial_image() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for required in [false, true] {
        let mut l = open(
            &rom,
            Query {
                require_power_on: required,
                ..Query::default()
            },
            RecordingOrigin::NextFrameBoundary,
            true,
        );
        l.remember_initial("snesVideoRam", 0, &[0xda, 0x8b])
            .unwrap();
        l.observe(Row {
            value: 0x8bda,
            ..usage(Reader::BgChr)
        })
        .unwrap();
        if required {
            assert!(l
                .report(0)
                .unwrap_err()
                .to_string()
                .contains("reset_release"));
        } else {
            let r = l.report(0).unwrap();
            assert!(r.get("selected_power_on_reads").is_none());
            assert_eq!(
                r["readers"]["bg_chr"]["unresolved_byte_reads"]["ppu_before_window"],
                14
            );
            assert_eq!(json!(l.initial)["reads"], 7);
        }
    }
}

#[test]
fn bad_initial_or_later_evidence_and_unobserved_writes_are_rejected() {
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    for field in [
        "power_seed",
        "power_draw_start",
        "power_draw_vram_end",
        "power_draw_cgram_end",
        "power_vram_sha256",
        "power_cgram_raw_sha256",
        "power_cgram_sha256",
        "power_commits",
        "power_resets",
        "power_host_writes",
    ] {
        let mut p = power_fence(true);
        p[field] = if field.ends_with("sha256") {
            power_fence(false)[field].clone()
        } else {
            json!(p[field].as_u64().unwrap() + 1)
        };
        let mut l = Ledger::new(&rom, Query::default(), POWER_BLOCK);
        l.power.start(RecordingOrigin::ResetRelease);
        assert!(l.check_fence(&p, position()).is_err(), "{field}");
        let mut l = open(&rom, Query::default(), RecordingOrigin::ResetRelease, true);
        assert!(l.check_fence(&p, position()).is_err(), "{field}");
    }
    for pos in [
        Position {
            epoch: 3,
            ..position()
        },
        Position {
            ordinal: 1,
            ..position()
        },
        Position {
            commits: 1,
            ..position()
        },
        Position {
            host_write_generation: 1,
            ..position()
        },
    ] {
        let mut l = Ledger::new(&rom, Query::default(), POWER_BLOCK);
        l.power.start(RecordingOrigin::ResetRelease);
        let mut p = power_fence(true);
        p["power_commits"] = json!(pos.commits);
        assert!(l.check_fence(&p, pos).is_err());
    }
    let mut l = open(&rom, Query::default(), RecordingOrigin::ResetRelease, true);
    assert!(l.check_fence(&power_fence(false), position()).is_err());
    assert!(l
        .observe(Row {
            value: 0x8bdb,
            ..usage(Reader::BgMap)
        })
        .is_err());
}

#[test]
fn power_queries_exclude_other_sources_and_partial_words() {
    for query in [
        Query {
            require_sram: true,
            ..Query::default()
        },
        Query {
            require_wram: true,
            ..Query::default()
        },
        Query {
            require_computed: true,
            ..Query::default()
        },
        Query {
            example_gap: Some(Gap::PpuBeforeWindow),
            ..Query::default()
        },
    ] {
        assert!(Query {
            require_power_on: true,
            ..query
        }
        .validate(1, 3)
        .is_err());
    }
    let rom = save_ram::cartridge(0x8000, 0x7fb0, 3);
    let mut l = open(
        &rom,
        Query {
            require_power_on: true,
            ..Query::default()
        },
        RecordingOrigin::ResetRelease,
        true,
    );
    let read = dma(10, 0, 0x2118, 0xda);
    l.observe(read).unwrap();
    l.observe(transfer(read, 0, Kind::VramWrite)).unwrap();
    l.observe(Row {
        value: 0x8bda,
        ..usage(Reader::BgMap)
    })
    .unwrap();
    assert!(l
        .report(0)
        .unwrap_err()
        .to_string()
        .contains("entirely from power-on"));
}
