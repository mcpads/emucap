use super::*;
use crate::bundle::recording_manifest::{ControllerPollWord, PollReplayFormat};
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: super::super::event::ClockPoint {
            domain: pad::CLOCK.into(),
            tick,
        },
        frame: 4,
        payload,
    }
}

fn window() -> Vec<EventEnvelope> {
    let cpu_fence = |ordinal, closing| json!({"epoch":2,"ordinal":ordinal,"closing":closing});
    let pad_fence = |ordinal, count, closing| json!({"epoch":2,"ordinal":ordinal,"next_cpu_ordinal":count,"closing":closing});
    vec![
        event("frame_boundary", 4, json!({})),
        event(cpu::NATIVE_PROFILE_FENCE, 12, cpu_fence(0, false)),
        event(pad::FENCE, 12, pad_fence(0, 0, false)),
        event(cpu::CPU, 12, json!({"epoch":2,"ordinal":0,"pc":0x12})),
        event(
            pad::READ,
            15,
            json!({"epoch":2,"ordinal":0,"owner_ordinal":0,"pc":0x12,
            "port":0xf28a,"reg15":0x80,"native":0xe5,"applied":0xe5,"supplied_word":0,"replayed":false}),
        ),
        event(cpu::CPU, 17, json!({"epoch":2,"ordinal":1,"pc":0x13})),
        event(pad::FENCE, 22, pad_fence(1, 2, true)),
        event(cpu::NATIVE_PROFILE_FENCE, 22, cpu_fence(2, true)),
        event("frame_completed", 5, json!({})),
    ]
}
fn check(rows: &[EventEnvelope], plan: Option<&ControllerPollReplay>) -> Result<Evidence> {
    let mut c = Checker::new(4, 5, true, plan);
    for row in rows {
        c.observe(row)?;
    }
    c.finish()
}
#[test]
fn counted_read_requires_real_owner_port_and_both_fences() {
    let rows = window();
    assert_eq!(check(&rows, None).unwrap().end, 1);
    let mut missing = rows.clone();
    missing.remove(4);
    assert!(check(&missing, None).is_err());
    for (i, key, value) in [
        (4, "reg15", json!(0x40)),
        (4, "port", json!(0x08a)),
        (4, "owner_ordinal", json!(1)),
        (4, "pc", json!(0x13)),
        (4, "epoch", json!(1)),
        (4, "applied", json!(0x25)),
        (2, "ordinal", json!(1)),
        (6, "ordinal", json!(0)),
        (6, "next_cpu_ordinal", json!(1)),
        (7, "closing", json!(false)),
    ] {
        let mut bad = rows.clone();
        bad[i].payload[key] = value;
        assert!(check(&bad, None).is_err(), "{i} {key}");
    }
    for (i, t) in [(2, 13), (4, 11), (4, 18), (6, 16), (7, 21)] {
        let mut bad = rows.clone();
        bad[i].clock.tick = t;
        assert!(check(&bad, None).is_err());
    }
    let mut moved = rows.clone();
    moved.swap(4, 5);
    assert!(check(&moved, None).is_err());
}
#[test]
fn replay_consumes_exact_entries_and_preserves_board_bits() {
    let plan = ControllerPollReplay {
        format: PollReplayFormat::Np2kaiOpnaV1,
        entries: vec![ControllerPollWord {
            xid_controls: None,
            selector: 0,
            controller_word: 0x18,
        }],
    };
    let mut rows = window();
    rows[4].payload["applied"] = json!(0xd8);
    rows[4].payload["supplied_word"] = json!(0x18);
    rows[4].payload["replayed"] = json!(true);
    assert_eq!(check(&rows, Some(&plan)).unwrap().replayed, 1);
    for key in ["supplied_word", "applied"] {
        let mut bad = rows.clone();
        bad[4].payload[key] = json!(0x58);
        assert!(check(&bad, Some(&plan)).is_err());
    }
    let mut extra = plan.clone();
    extra.entries.push(extra.entries[0].clone());
    assert!(check(&rows, Some(&extra)).is_err());
    rows.remove(4);
    rows[5].payload["ordinal"] = json!(0);
    assert!(check(&rows, Some(&plan)).is_err());
    assert_eq!(check(&rows, None).unwrap().end, 0);
}

#[test]
fn empty_frame_preserves_independent_read_counter_at_the_frame_seam() {
    let mut rows = window();
    rows.remove(7);
    // A second frame has no dispatch or guest I/O and still emits both read fences.
    let mut second = vec![
        event("frame_boundary", 5, json!({})),
        event(
            pad::FENCE,
            22,
            json!({"epoch":2,"ordinal":1,"next_cpu_ordinal":2,"closing":false}),
        ),
        event(
            pad::FENCE,
            26,
            json!({"epoch":2,"ordinal":1,"next_cpu_ordinal":2,"closing":true}),
        ),
        event(
            cpu::NATIVE_PROFILE_FENCE,
            26,
            json!({"epoch":2,"ordinal":2,"closing":true}),
        ),
        event("frame_completed", 6, json!({})),
    ];
    for row in &mut second {
        row.frame = 5;
    }
    rows.extend(second);
    let check = |rows: &[EventEnvelope]| -> Result<Evidence> {
        let mut check = Checker::new(4, 6, true, None);
        for row in rows {
            check.observe(row)?;
        }
        check.finish()
    };
    let ok = check(&rows).unwrap();
    assert_eq!((ok.end, ok.end_cpu, ok.fields.len()), (1, 2, 2));
    for field in ["ordinal", "next_cpu_ordinal", "epoch"] {
        let mut bad = rows.clone();
        bad[9].payload[field] = json!(9);
        assert!(check(&bad).is_err());
    }
    let mut forged = rows[4].clone();
    forged.frame = 5;
    forged.clock.tick = 22;
    forged.payload["ordinal"] = json!(1);
    rows.insert(10, forged);
    assert!(check(&rows).is_err());
}
