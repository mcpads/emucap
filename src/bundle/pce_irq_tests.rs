use super::*;
use serde_json::{json, Value};

fn trial() -> Vec<EventEnvelope> {
    let mut rows = Vec::new();
    let mut emit = |class: &str, frame: u64, tick: u64, mut payload: Value| {
        payload["epoch"] = json!(2);
        rows.push(
            serde_json::from_value(
                json!({"sequence":rows.len(),"class":class,"contract_sha256":"a".repeat(64),
            "frame":frame, "clock":{"tick":tick,"domain":CLOCK},"payload":payload}),
            )
            .unwrap(),
        );
    };
    emit("frame_boundary", 2, 0, json!({}));
    emit(CPU_FENCE, 2, 100, json!({"ordinal":100,"closing":false}));
    emit(
        FENCE,
        2,
        100,
        json!({"next_cpu_ordinal":100,"accepted":33,"closing":false}),
    );
    emit(CPU, 2, 100, json!({"ordinal":100}));
    emit(
        EVENT,
        2,
        150,
        json!({"index":33,"next_cpu_ordinal":101,"start_tick":126,"end_tick":150,
        "pc":0xfe00,"vector":0xfffa,"handler_pc":0xe100,"sp":1,"pushed_p":0x29,"handler_sp":254,
        "handler_p":0x15,"stack_mpr":0xf8,"vector_mpr":0,"speed":1}),
    );
    emit("frame_completed", 2, 0, json!({}));
    emit("frame_boundary", 3, 0, json!({}));
    emit(
        CPU,
        3,
        150,
        json!({"ordinal":101,"pc":0xe100,"s":254,"p":0x15,"mpr1":248,"mpr7":0,"speed":1,"physical":0x100}),
    );
    emit(
        FENCE,
        3,
        180,
        json!({"accepted":34,"next_cpu_ordinal":102,"closing":true}),
    );
    emit(CPU_FENCE, 3, 180, json!({"ordinal":102,"closing":true}));
    emit("frame_completed", 3, 0, json!({}));
    rows
}
fn check(events: &[EventEnvelope]) -> Result<(Interval, Vec<u8>)> {
    let mut observed = Observed::default();
    let mut hash = Sha256::new();
    for e in events {
        observed.observe(e, Some(&mut hash))?;
    }
    Ok((
        observed.result(RecordingOrigin::NextFrameBoundary)?,
        hash.finalize().to_vec(),
    ))
}

#[test]
fn service_can_straddle_a_frame_but_requires_actual_next_fetch_and_both_counter_pairs() {
    let rows = trial();
    let (span, digest) = check(&rows).unwrap();
    assert_eq!(
        (
            span.first_accepted,
            span.end_accepted,
            span.irq1,
            span.irq2,
            span.timer
        ),
        (33, 34, 0, 0, 1)
    );
    for i in [1, 2, 4, 7, 8, 9, 10] {
        let mut missing = rows.clone();
        missing.remove(i);
        assert!(
            check(&missing).is_err(),
            "accepted omitted {}",
            rows[i].class
        );
    }
    for (row, key, value) in [
        (2, "next_cpu_ordinal", 99),
        (4, "epoch", 3),
        (4, "index", 32),
        (4, "next_cpu_ordinal", 100),
        (4, "vector", 0xfffc),
        (4, "pushed_p", 0x39),
        (4, "handler_sp", 255),
        (4, "start_tick", 130),
        (4, "handler_pc", 0xe101),
        (4, "stack_mpr", 0xf9),
        (4, "vector_mpr", 1),
        (4, "handler_p", 0x05),
        (4, "speed", 0),
        (7, "physical", 0x8100),
        (8, "accepted", 35),
        (9, "ordinal", 101),
    ] {
        let mut bad = rows.clone();
        bad[row].payload[key] = json!(value);
        assert!(check(&bad).is_err(), "accepted mutation of {key}");
    }
    let mut changed = rows.clone();
    changed[4].payload["pc"] = json!(0xfe01); // The interrupted PC is supplied by the service.
    assert_ne!(check(&changed).unwrap().1, digest);
    for e in &mut changed {
        e.payload["epoch"] = json!(99);
    }
    assert_eq!(check(&changed).unwrap().1, {
        let mut r = rows;
        r[4].payload["pc"] = json!(0xfe01);
        check(&r).unwrap().1
    });
}

#[test]
fn zero_acceptances_still_require_count_seam_and_matching_fence_ticks() {
    let mut rows = trial();
    rows.remove(4);
    rows[7].payload["accepted"] = json!(33);
    let (mut total, _) = check(&rows).unwrap();
    total.extend(Interval::empty(33)).unwrap();
    assert!(total.extend(Interval::empty(34)).is_err());
    assert_eq!(total, Interval::empty(33));
    rows[7].clock.tick -= 1;
    assert!(check(&rows).is_err());
}

#[test]
fn reject_zero_epoch_and_the_first_service_beyond_native_frame_capacity() {
    let mut rows = trial();
    for e in &mut rows {
        e.payload["epoch"] = json!(0);
    }
    assert!(check(&rows).is_err());
    let rows = trial();
    let mut observed = Observed::default();
    for e in &rows[..4] {
        observed.observe(e, None).unwrap();
    }
    observed.frame_services = 8192;
    assert!(observed.observe(&rows[4], None).is_err());
    let mut empty = Observed {
        phase: Phase::Closed,
        interval: Some(Interval::empty(0)),
        ..Default::default()
    };
    assert!(empty.result(RecordingOrigin::ResetRelease).is_err());
    assert!(empty.result(RecordingOrigin::NextFrameBoundary).is_ok());
    empty.next = 1;
    assert!(empty.result(RecordingOrigin::ResetRelease).is_ok());
}
