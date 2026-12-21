use super::*;
use serde_json::{json, Value};
fn ev(class: &str, tick: u64, p: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: super::super::event::ClockPoint {
            domain: pad::CLOCK.into(),
            tick,
        },
        frame: 4,
        payload: p,
    }
}
fn window() -> Vec<EventEnvelope> {
    let cp = |n, c| json!({"epoch":2,"ordinal":n,"closing":c});
    let fence =
        |n, c, cpu| json!({"ordinal":n,"epoch":2,"closing":c,"next_cpu_ordinal":cpu,"pending":0});
    vec![
        ev("frame_boundary", 4, json!({})),
        ev(sh4::FENCE, 12, cp(0, false)),
        ev(pad::FENCE, 15, fence(0, false, 0)),
        ev(sh4::CPU, 12, json!({"epoch":2,"ordinal":0})),
        ev(
            pad::PUBLICATION,
            21,
            json!({"epoch":2,"ordinal":0,"next_cpu_ordinal":1,"sample_tick":17,"descriptor":0xc000000,
         "destination":0xc000100,"request":0x01002009,"swapped":false,"native_le":"0800230300000001ffff000080808080",
         "applied_le":"0800230300000001ffff000080808080","supplied_word":0,"replayed":false}),
        ),
        ev(pad::FENCE, 22, fence(1, true, 1)),
        ev(sh4::FENCE, 20, cp(1, true)),
        ev("frame_completed", 5, json!({})),
    ]
}
fn check(rows: Vec<EventEnvelope>) -> Result<Evidence> {
    let mut checker = Checker::new(
        4,
        5,
        crate::bundle::recording_manifest::RecordingOrigin::ExternalSaveAlignment,
        None,
    );
    for e in rows {
        checker.observe(&e)?;
    }
    checker.finish()
}
#[test]
fn excludes_missing_reordered_and_relabelled_publications() {
    let rows = window();
    assert_eq!(check(rows.clone()).unwrap().end, 1);
    let mut lost = rows.clone();
    lost.remove(4);
    assert!(check(lost).is_err());
    let mut reordered = rows.clone();
    reordered.swap(3, 4);
    assert!(check(reordered).is_err());
    for (i, key, value) in [
        (2, "pending", json!(1)),
        (2, "ordinal", json!(7)),
        (4, "epoch", json!(6)),
        (4, "sample_tick", json!(22)),
        (4, "next_cpu_ordinal", json!(2)),
        (4, "request", json!(1)),
        (4, "destination", json!(0)),
        (4, "applied_le", json!("0800230300000001ffff000080808081")),
        (5, "ordinal", json!(2)),
        (5, "closing", json!(false)),
    ] {
        let mut bad = rows.clone();
        bad[i].payload[key] = value;
        assert!(check(bad).is_err(), "{i}:{key}");
    }
}
