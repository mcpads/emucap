use super::super::ledger::Origin;
use super::super::PIXEL_BLOCK;
use super::color::{Controls, Gate, Operand};
use super::source::Source;
use super::*;
use flate2::{write::ZlibEncoder, Compression};
use std::io::Write;

#[test]
fn requests_are_bounded_distinct_and_match_the_selected_frame() {
    let a = PixelPoint::from_str("17,511,477").unwrap();
    let b = PixelPoint::from_str("19,32,77").unwrap();
    for text in ["1,,2", "1,2", "0,2,3,4", "5,-1,4", "6,70000,2"] {
        assert!(PixelPoint::from_str(text).is_err());
    }
    let points = PixelRequests::try_from([a, b].as_slice()).unwrap();
    assert!(points.validate(17, 20, None).is_ok());
    assert!(points.validate(17, 19, None).is_err());
    assert!(points.validate(17, 20, Some(17)).is_err());
    let query = Query {
        pixels: points,
        ..Query::default()
    };
    assert!(require_profile(&query, PIXEL_BLOCK, 32768).is_ok());
    assert!(require_profile(&query, super::super::POWER_BLOCK, 32768).is_err());
    assert!(PixelRequests::try_from([a; 17].as_slice()).is_err());
    assert!(PixelRequests::try_from([a, a].as_slice())
        .unwrap()
        .validate(17, 20, None)
        .is_err());
    let invalid = PixelPoint { y: 478, ..a };
    assert!(PixelRequests::try_from([invalid].as_slice())
        .unwrap()
        .validate(17, 20, None)
        .is_err());
    assert!(serde_json::to_value(Query::default())
        .unwrap()
        .get("pixels")
        .is_none());
}

fn packed(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn output_packets_are_dense_and_inflate_to_exactly_one_bounded_stream() {
    let mut r = Replay::new(&Query::default(), PIXEL_BLOCK);
    let first = json!({"offset":0,"data":"010203"});
    r.append(&first).unwrap();
    for bad in [first, json!({"offset":3,"data":"01"})] {
        assert!(r.append(&bad).is_err());
    }
    r.packed = vec![0; MAX_PACKED];
    assert!(r.append(&json!({"offset":MAX_PACKED,"data":"00"})).is_err());
    r.packed = packed(&[0; 4096]);
    unpack(&r.packed, &mut r.decoded, 4096).unwrap();
    assert!(unpack(&r.packed, &mut r.decoded, 4095).is_err());
    assert!(unpack(&r.packed, &mut r.decoded, 4097).is_err());
    r.packed.extend(packed(&[]));
    assert!(unpack(&r.packed, &mut r.decoded, 4096).is_err());
    r.packed = packed(&[0; 4096]);
    r.packed.pop();
    assert!(unpack(&r.packed, &mut r.decoded, 4096).is_err());
}

fn source(rgb: u16) -> Source {
    let mut raw = [0; 32];
    raw[24..26].copy_from_slice(&rgb.to_le_bytes());
    Source::decode(&raw)
}

fn math(mode: u8) -> Controls {
    let mut raw = [0; 16];
    raw[8] = 7;
    raw[11] = 15;
    raw[13] = mode;
    Controls::decode(&raw).unwrap()
}

#[test]
fn clipping_prevention_halving_and_fixed_fallback_have_distinct_effects() {
    let gate = Gate {
        enabled: true,
        sub_visible: true,
    };
    let (a, b) = (source(30), source(12));
    let blend = |mode| math(mode).compose(&a, Some(&b), gate, false);
    assert_eq!(blend(0x40).rgb, 31);
    assert_eq!(blend(0x60).rgb, 21);
    assert_eq!(blend(0x70).rgb, 9);
    assert_eq!(blend(0x61).rgb, 12); // conditional clip cancels half
    assert_eq!(blend(0x63).rgb, 6); // unconditional clip leaves it set
    assert_eq!(blend(0xec).rgb, 30); // always prevent
    assert_eq!(blend(0xe8).rgb, 30); // prevent inside
    assert_eq!(blend(0x68).rgb, 21);
    assert_eq!(blend(0x20).rgb, 18);
    assert!(blend(0x63).half && !blend(0x61).half);
    let fallback = math(0x60).compose(
        &a,
        Some(&b),
        Gate {
            sub_visible: false,
            ..gate
        },
        false,
    );
    assert_eq!(
        (fallback.operand, fallback.rgb, fallback.half),
        (Operand::Fixed, 31, false)
    );
    let left = math(0x60).compose(&b, None, gate, true);
    assert_eq!((left.operand, left.rgb), (Operand::LeftEdge, 6));
    assert_eq!(math(0x70).compose(&b, Some(&a), gate, true).rgb, 0);
    let mut dark = math(0x60);
    dark.brightness = 9;
    assert_eq!(dark.compose(&a, Some(&b), gate, false).rgb, 12);
}

pub(super) fn row(kind: Kind, ordinal: u32, offset: u32, value: u16) -> Row {
    Row {
        ordinal,
        frame: 2,
        master: u64::from(ordinal) * 2,
        cpu: 1,
        bus: 2,
        actor: 0,
        offset,
        owner: 1,
        value,
        kind,
        opcode: 0,
    }
}

fn sample(samples: &mut Samples, reader: Reader, ordinal: u32, offset: u32, value: u16) {
    let r = row(Kind::Use(reader), ordinal, offset, value);
    samples.observe(r);
    samples.capture(
        r,
        reader,
        [0; 2],
        &[
            Cell::new(value as u8, Origin::Direct(ordinal * 2)),
            Cell::new((value >> 8) as u8, Origin::Direct(ordinal * 2 + 1)),
        ],
    );
}

#[test]
fn cached_pattern_survives_a_write_but_replaced_palette_does_not() {
    let mut reads = Samples::default();
    sample(&mut reads, Reader::BgMap, 1, 512, 0);
    sample(&mut reads, Reader::BgChr, 2, 0, 0x80);
    sample(&mut reads, Reader::Palette, 3, 2, 0x1234);
    reads.observe(row(Kind::VramWrite, 4, 0, 0));
    reads.observe(row(Kind::CgramWrite, 5, 2, 0x1234));
    sample(&mut reads, Reader::Palette, 6, 2, 0x1234);
    assert!(reads.check_cut(4, 8).is_ok());
    assert!(reads.check_cut(4, 7).is_err());
    assert!(reads.check_cut(4, 11).is_err());
    assert!(reads.check_cut(7, 14).is_err());
    let mut raw = [0; 32];
    raw[0] = 1;
    raw[4] = 2;
    raw[20] = 3;
    raw[24..26].copy_from_slice(&0x1234u16.to_le_bytes());
    raw[27] = 8;
    raw[28] = 7;
    let mut c = math(0);
    c.flags = 8;
    c.cut = 4;
    Source::decode(&raw).verify(0, true, &c, &reads).unwrap();
    c.cut = 5;
    assert!(Source::decode(&raw).verify(0, true, &c, &reads).is_err());
    raw[20] = 6;
    assert!(Source::decode(&raw).verify(0, true, &c, &reads).is_err());
    c.cut = 6;
    let mut src = Source::decode(&raw);
    src.verify(0, true, &c, &reads).unwrap();
    let json = src
        .describe(
            &reads,
            &History {
                steps: &[],
                proofs: &[],
                power: None,
                prefix: 512,
            },
        )
        .unwrap();
    assert_eq!(json["palette"]["low"]["file_offset"], 524);
    assert_eq!(json["palette"]["first_use"]["target"], "shared");
    assert_eq!(json["palette"]["first_use"]["pixel_x"], 0);
    assert!(json["map"]["first_use"].get("pixel_x").is_none());
    assert_eq!(json["chr"][0]["low"]["prg_offset"], 4);
    raw[4] = 4;
    assert!(Source::decode(&raw).verify(0, true, &c, &reads).is_err());
}

#[test]
fn a_render_clock_cannot_wrap_past_the_opening_fence() {
    let frame = Frame {
        frame: 2,
        scale: 1,
        lines: 224,
        start: u64::MAX - 1,
        end: u64::MAX,
    };
    let mut pair = [0; PAIR_BYTES];
    pair[26] = 6;
    pair[58] = 6;
    pair[68] = 2;
    pair[74] = 8;
    let error = frame
        .replay(
            &pair.repeat(256 * 224),
            &Samples::default(),
            &mut Vec::new(),
            None,
            None,
        )
        .unwrap_err();
    assert!(error.to_string().contains("render clock overflow"));
}

#[test]
fn progressive_overscan_replays_all_rows_and_uses_the_actual_buffer_digest() {
    let point = PixelPoint {
        frame: 17,
        x: 511,
        y: 477,
    };
    let mut replay = Replay::new(
        &Query {
            pixels: PixelRequests::try_from([point].as_slice()).unwrap(),
            ..Query::default()
        },
        PIXEL_BLOCK,
    );
    let empty = hex::encode(Sha256::digest([]));
    let open = json!({"output_frame":17,"output_width":0,"output_overscan":0,"pixel_bytes":0,
        "pixels_sha256":empty,"output_sha256":empty});
    assert!(replay.begin(&open, 16).is_err());
    replay.begin(&open, 17).unwrap();
    let mut pair = [0; PAIR_BYTES];
    pair[26] = 6;
    pair[58] = 6;
    pair[74] = 0x88;
    pair[75] = 15;
    replay.packed = packed(&pair.repeat(256 * 239));
    let mut close = json!({"output_frame":18,"output_width":512,"output_overscan":1,"pixel_bytes":replay.packed.len(),
        "pixels_sha256":hex::encode(Sha256::digest(&replay.packed)),
        "output_sha256":hex::encode(Sha256::digest(vec![0;512*478*2]))});
    let pos = Position::default();
    let history = History {
        steps: &[],
        proofs: &[],
        power: None,
        prefix: 0,
    };
    replay
        .close(&close, 17, pos, pos, &Memory::default(), &history)
        .unwrap();
    let report = replay.report().unwrap();
    assert_eq!(report["selected"]["active_pixels"], 512 * 478);
    assert_eq!(report["selected"]["padding_pixels"], 0);
    assert_eq!(
        report["last_selected_frame"]["crop_224_sha256"],
        hex::encode(Sha256::digest(vec![0; 512 * 448 * 2]))
    );
    assert_eq!(report["examples"][0]["scanline"], 239);
    close["output_sha256"] = json!("0".repeat(64));
    assert!(replay
        .close(&close, 17, pos, pos, &Memory::default(), &history)
        .is_err());
}

#[test]
fn reverse_lookup_follows_uses_instead_of_identical_bytes_or_hidden_screen_selections() {
    let query = Query {
        pixel_prg_offset: Some(0x400),
        ..Query::default()
    };
    assert!(require_profile(&query, PIXEL_BLOCK, 0x400).is_err());
    assert!(require_profile(&query, super::super::POWER_BLOCK, 0x8000).is_err());
    let mut replay = Replay::new(&query, PIXEL_BLOCK);
    let mut pair = [0; PAIR_BYTES];
    // Both backdrop lanes have value 3. Only the low one came from $400.
    let row = row(Kind::Use(Reader::Palette), 1, 0, 0x303);
    replay.observe(row);
    replay.sample(
        row,
        Reader::Palette,
        &[
            Cell::new(3, Origin::Direct(0x400)),
            Cell::new(3, Origin::Direct(0x401)),
        ],
        &[],
    );
    for i in [0, 32] {
        pair[i + 20] = 1;
        pair[i + 24] = 3;
        pair[i + 25] = 3;
        pair[i + 26] = 5;
    }
    pair[64] = 1;
    pair[68] = 2;
    pair[75] = 15;
    let mut raw = pair.repeat(256 * 224);
    raw[75] = 0;
    raw[PAIR_BYTES + 77] = 3; // always clip
    let frame = Frame {
        frame: 2,
        scale: 2,
        lines: 224,
        start: 0,
        end: 3,
    };
    frame
        .replay(
            &raw,
            &replay.samples,
            &mut replay.output,
            Some(&mut replay.totals),
            None,
        )
        .unwrap();
    let hits = replay.totals.matches[0].describe(0x400);
    assert_eq!(hits["selected_main_pairs"], 256 * 224);
    assert_eq!(hits["selected_sub_pairs"], 256 * 224);
    assert_eq!(hits["output_pixels"], (256 * 224 - 2) * 4);
    assert_eq!(hits["operand_pixels"], 0);
    assert_eq!(hits["first"], json!({"frame":2,"x":4,"y":14}));
    assert_eq!(hits["last"], json!({"frame":2,"x":511,"y":461}));
    let history = History {
        steps: &[],
        proofs: &[],
        power: None,
        prefix: 0,
    };
    let first = frame
        .explain(
            replay.totals.matches[0].first.unwrap(),
            &raw,
            &replay.samples,
            &replay.output,
            &history,
        )
        .unwrap();
    let palette = &first["main"]["palette"];
    assert_eq!(palette["low"]["matched_prg_input"], true);
    assert!(palette["high"].get("matched_prg_input").is_none());
}

#[test]
fn batch_is_bounded_ordered_and_separate_from_single_offset() {
    let bytes: Vec<u32> = (0..32).rev().collect();
    let query = Query {
        pixel_prg_offsets: bytes.as_slice().try_into().unwrap(),
        ..Query::default()
    };
    assert_eq!(query.offsets(), bytes);
    assert!(query.validate(1, 2).is_ok());
    assert!(Query {
        pixel_prg_offset: Some(42),
        ..query
    }
    .validate(1, 2)
    .is_err());
    assert!(require_profile(&query, PIXEL_BLOCK, 31).is_err());
    assert!(require_profile(&query, super::super::POWER_BLOCK, 32).is_err());
    for invalid in [vec![1], vec![3, 2, 3], (0..33).collect()] {
        assert!(PrgOffsets::try_from(invalid.as_slice()).is_err());
    }
    let requested = reverse::Requested::new(query.offsets());
    let lanes = [
        Cell::new(3, Origin::Direct(0)),
        Cell::new(3, Origin::Direct(31)),
    ];
    let masks = requested.match_bytes(&lanes, &[]);
    assert_eq!(masks, [1 << 31, 1]);
    let mut path = json!({"calculation":{"prg_inputs":[0,31]}});
    requested.annotate(&mut path, masks[0] | masks[1]);
    assert_eq!(path["matched_prg_inputs"], json!([31, 0]));
    let mut other = json!({});
    requested.annotate(&mut other, masks[0]);
    let point = json!({"previous_main":{"chr":[{"low":path,"high":other}]}});
    let filtered = reverse::for_offset(point, 31);
    let chr = &filtered["previous_main"]["chr"][0];
    assert_eq!(
        chr["low"],
        json!({"matched_prg_input":true,"calculation":{"prg_inputs":[0,31]}})
    );
    assert_eq!(chr["high"], json!({}));
}

#[test]
fn all_carried_hits_share_one_more_scan_even_with_more_than_sixteen_points() {
    let bytes: Vec<u32> = (0..32).collect();
    let query = Query {
        frame: Some(4),
        pixel_prg_offsets: bytes.as_slice().try_into().unwrap(),
        ..Query::default()
    };
    let calls = std::cell::Cell::new(0);
    let result=with_example(query, |q| {
        calls.set(calls.get()+1);
        let first=q.pixels.is_empty();
        assert_eq!(first, calls.get()==1);
        let mut examples=Vec::new();
        let mut rows=Vec::new();
        for i in 0..32 {
            let point=PixelPoint{frame:4,x:i.min(30),y:2};
            let mut row=json!({"prg_offset":i,"first":point,"first_example":null});
            if !first {
                let slot=usize::from(point.x);
                assert_eq!(q.pixels.as_slice()[slot], point);
                let example=json!({"frame":4,"x":point.x,"y":2,"field_source":{"kind":"previous_field"}});
                row["first_example"]=example.clone();
                if slot==examples.len() {examples.push(example);}
            }
            rows.push(row);
        }
        assert_eq!(q.pixels.len,examples.len());
        Ok(json!({"manifest_sha256":"same","media_sha256":"cart","event_block":super::super::FIELD_BLOCK,
            "result":{"pixels":{"prg_lookups":rows,"examples":examples,"output_stream_sha256":"verified"}}}))
    }).unwrap();
    assert_eq!(calls.get(), 2);
    let pixels = &result["result"]["pixels"];
    assert_eq!(pixels["examples"], json!([]));
    assert_eq!(pixels["prg_lookups"][31]["first_example"]["x"], 30);
}
