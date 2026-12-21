use super::super::render::Totals;
use super::super::source::Samples;
use super::super::tests::row;
use super::super::{Cell, Kind, Origin, Query, Reader, Replay};
use super::*;

fn latch(frame: u64, copy: bool, start: bool, base: &str) -> Value {
    json!({"field_odd":u8::from(frame.is_multiple_of(2)), "field_copy":u8::from(copy),
           "field_start":u8::from(start),"field_latch_rows":7,
           "field_base_sha256":base,"output_sha256":base})
}

fn screen(frame: u64, lines: usize) -> Frame {
    Frame {
        frame,
        scale: 2,
        lines,
        start: 0,
        end: 3,
    }
}

fn blank() -> [u8; PAIR_BYTES] {
    let mut pair = [0; PAIR_BYTES];
    pair[26] = 6;
    pair[58] = 6;
    pair[74] = 8;
    pair[75] = 31;
    pair
}

#[test]
fn rejects_bad_opening_parity_handoff_and_progressive_interlace_flags() {
    let empty = hex::encode(Sha256::digest([]));
    let zero = hex::encode(Sha256::digest(vec![0; FULL * 2]));
    let mut p = latch(1, false, false, &empty);
    p["field_latch_rows"] = json!(0);
    Fields::begin(&p).unwrap();
    for name in [
        "field_latch_rows",
        "field_odd",
        "field_start",
        "field_copy",
        "field_base_sha256",
    ] {
        let mut bad = p.clone();
        bad[name] = json!(1);
        assert!(Fields::begin(&bad).is_err());
    }
    let mut raw = blank().repeat(224 * 256);
    let one = screen(1, 224);
    let two = screen(2, 224);
    assert!(one
        .replay(&raw, &Samples::default(), &mut vec![], None, None)
        .is_err());
    assert!(Fields::default().latch(&p, &one, &raw, true).is_err());
    let p = latch(1, false, true, &zero);
    let mut fields = Fields::default();
    fields.latch(&p, &one, &raw, true).unwrap();
    fields.latch.check_setini(1, false).unwrap();
    assert!(fields.latch.check_setini(0, false).is_err());
    assert!(fields.latch.check_setini(5, false).is_err());
    assert!(fields.latch(&p, &two, &raw, true).is_err());
    assert!(fields
        .latch(&latch(2, false, true, &zero), &two, &raw, true)
        .is_err());
    let mut fields = Fields::default();
    fields.latch(&p, &one, &raw, true).unwrap();
    assert!(fields
        .latch(&latch(2, true, true, &empty), &two, &raw, true)
        .is_err());
    raw[75] |= 32;
    assert!(one
        .replay(&raw, &Samples::default(), &mut vec![], None, None)
        .is_err());
}

#[test]
fn retained_colors_hits_and_border_survive_a_filtered_mixed_overscan_seam() {
    let mut replay = Replay::new(
        &Query {
            pixel_prg_offset: Some(0x400),
            ..Query::default()
        },
        super::super::super::FIELD_BLOCK,
    );
    let sample = row(Kind::Use(Reader::Palette), 1, 0, 0x303);
    replay.observe(sample);
    replay.sample(
        sample,
        Reader::Palette,
        &[
            Cell::new(3, Origin::Direct(0x400)),
            Cell::new(3, Origin::Direct(0x401)),
        ],
        &[],
    );
    let mut pair = [0; PAIR_BYTES];
    for i in [0, 32] {
        pair[i + 20] = 1;
        pair[i + 24] = 3;
        pair[i + 25] = 3;
        pair[i + 26] = 5;
    }
    pair[64] = 1;
    pair[68] = 2;
    pair[75] = 31;
    let raw = pair.repeat(224 * 256);
    let mut expected = vec![0u8; FULL * 2];
    for y in (14..462).step_by(2) {
        expected[y * 1024..(y + 1) * 1024].fill(3);
    }
    let zero = hex::encode(Sha256::digest(vec![0; FULL * 2]));
    let hash = hex::encode(Sha256::digest(&expected));
    let mut start = latch(1, false, true, &zero);
    start["output_sha256"] = json!(hash);
    let mut fields = Fields::default();
    let one = screen(1, 224);
    fields.latch(&start, &one, &raw, false).unwrap();
    let mut output = vec![];
    one.replay(&raw, &replay.samples, &mut output, None, Some(&mut fields))
        .unwrap();
    assert_eq!(output, expected);
    let pt = |frame, x, y| PixelPoint { frame, x, y };
    assert!(fields.anticipate(&one, pt(2, 1, 14)));
    assert!(!fields.anticipate(&one, pt(2, 1, 15)));
    assert!(matches!(
        fields.owner(&one, pt(1, 0, 15), &raw),
        Ok(Owner::Zero)
    ));
    assert!(matches!(
        fields.owner(&one, pt(1, 0, 13), &raw),
        Ok(Owner::Border)
    ));

    let two = screen(2, 239);
    let mut next = blank().repeat(239 * 256);
    // A progressive first pair overwrites both rows. The following pair
    // retains the previous even row, including its exact PRG match.
    next[7 * 256 * PAIR_BYTES + 75] = 15;
    let mut totals = Totals::default();
    fields
        .latch(&latch(2, true, true, &hash), &two, &next, true)
        .unwrap();
    two.replay(
        &next,
        &Samples::default(),
        &mut output,
        Some(&mut totals),
        Some(&mut fields),
    )
    .unwrap();
    expected[14 * 1024..14 * 1024 + 4].fill(0);
    assert_eq!(output, expected);
    assert!(matches!(
        fields.owner(&two, pt(2, 1, 14), &next),
        Ok(Owner::Drawn(false))
    ));
    assert!(matches!(
        fields.owner(&two, pt(2, 2, 14), &next),
        Ok(Owner::Carried)
    ));
    assert!(matches!(
        fields.owner(&two, pt(2, 0, 0), &next),
        Ok(Owner::OldBorder)
    ));
    let matched = totals.matches[0].describe(0x400);
    assert_eq!(matched["selected_main_pairs"], 0);
    assert_eq!(matched["output_pixels"], 224 * 512 - 2);
    assert_eq!(matched["first"], json!(pt(2, 2, 14)));
    assert_eq!(matched["last"], json!(pt(2, 511, 460)));
    assert_eq!(totals.describe()["padding_pixels"], 15 * 512);
    let stats = fields.report();
    assert_eq!(stats["mixed_frames"], 1);
    assert_eq!(stats["selected"]["retained_pixels"], 224 * 512 - 2);
    assert_eq!(stats["selected"]["written_pixels"], 239 * 512 + 2);
    assert_eq!(stats["selected"]["carried_border_pixels"], 15 * 512);
    assert_eq!(stats["selected"]["zero_seed_pixels"], 0);
}

#[test]
fn carried_example_cannot_be_resolved_against_a_changed_chain() {
    let first = json!({"frame":2,"x":3,"y":4});
    let mut receipt = json!({"manifest_chain_sha256":"pinned","media_sha256":"cart",
        "query":{"frame":2},"event_block":super::super::super::FIELD_BLOCK,
        "result":{"pixels":{"output_stream_sha256":"output","prg_lookup":{"first":first,"first_example":null}}}});
    let mut answer = receipt.clone();
    answer["result"]["pixels"]["examples"] =
        json!([{"frame":2,"x":3,"y":4,"field_source":{"kind":"previous_field"}}]);
    answer["result"]["pixels"]["prg_lookup"]["first_example"] =
        answer["result"]["pixels"]["examples"][0].clone();
    let query = Query {
        frame: Some(2),
        pixel_prg_offset: Some(0x2300),
        ..Query::default()
    };
    let check = |receipt: &Value| {
        super::super::with_example(query, |q| {
            assert_eq!(q.frame, Some(2));
            assert_eq!(q.pixel_prg_offset, Some(0x2300));
            Ok(if q.pixels.is_empty() {
                receipt.clone()
            } else {
                answer.clone()
            })
        })
    };
    let ok = check(&receipt).unwrap();
    assert_eq!(
        ok["result"]["pixels"]["prg_lookup"]["first_example"]["x"],
        3
    );
    receipt["manifest_chain_sha256"] = json!("changed");
    assert!(check(&receipt).is_err());
}
