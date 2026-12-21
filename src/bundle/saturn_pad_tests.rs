use super::*;
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        frame: 0,
        clock: super::super::event::ClockPoint {
            domain: "saturn.smpc_bus_cycle".into(),
            tick,
        },
        payload,
    }
}
fn fence(stage: u64, packed: u64, count: u64, reports: u64, closing: bool) -> EventEnvelope {
    event(
        FENCE,
        0,
        json!({"epoch":1,"ordinal":count+reports,"samples":count,"reports":reports,"aborts":0,
        "next_cpu_ordinal":0,"stage":stage,"packed":packed,"closing":closing}),
    )
}
fn sample(index: u64, sel: u64, bus: u64) -> EventEnvelope {
    event(
        EVENT,
        0,
        json!({"epoch":1,"index":index,"kind":0,"next_cpu_ordinal":0,"selector":sel,
        "native_bus":bus,"applied_bus":bus,"supplied_word":0,"replayed":false,"report_high":0,"report_low":0,"last_oreg":0}),
    )
}

#[test]
fn partial_report_validates_native_suffix_with_exact_inherited_nibbles() {
    let profile = Profile {
        saved: Some((2, 0xec)),
        plan: None,
    };
    let mut s = Observed::default();
    let observe = |s: &mut Observed, e: &EventEnvelope| s.observe(e, &profile, None);
    observe(
        &mut s,
        &event(
            master::FENCE,
            0,
            json!({"epoch":1,"ordinal":0,"closing":false}),
        ),
    )
    .unwrap();
    assert!(observe(&mut s, &fence(2, 0xdc, 0, 0, false)).is_err());
    let mut s = Observed::default();
    observe(
        &mut s,
        &event(
            master::FENCE,
            0,
            json!({"epoch":1,"ordinal":0,"closing":false}),
        ),
    )
    .unwrap();
    observe(&mut s, &fence(2, 0xec, 0, 0, false)).unwrap();
    observe(&mut s, &sample(0, 2, 0x5a)).unwrap();
    observe(&mut s, &sample(1, 0, 0x19)).unwrap();
    let report = event(
        EVENT,
        0,
        json!({"epoch":1,"index":2,"kind":1,"next_cpu_ordinal":0,"selector":0,"native_bus":0,"applied_bus":0,
        "supplied_word":0,"replayed":false,"report_high":0xea,"report_low":0x9f,"last_oreg":3}),
    );
    observe(&mut s, &report).unwrap();
    observe(&mut s, &fence(0, 0, 2, 1, true)).unwrap();
    observe(
        &mut s,
        &event(
            master::FENCE,
            0,
            json!({"epoch":1,"ordinal":0,"closing":true}),
        ),
    )
    .unwrap();
    let a = s.result(&profile).unwrap();
    let mut b = a;
    b.opening.packed ^= 1;
    assert!(a.start().extend(b).is_err());
}

#[test]
fn pad_pin_predicates_preserve_identity_and_mechanical_direction_pairs() {
    for v in 0..16 {
        assert_eq!(word_valid(3, v), matches!(v, 4 | 12));
        assert_eq!(word_valid(1, v), v & 3 != 0 && v & 12 != 0);
        assert!(word_valid(0, v) && word_valid(2, v));
    }
    assert!(!word_valid(4, 0));
    assert!(!word_valid(0, 16));
    assert!(!valid_partial(2, 0xe0));
    assert!(!valid_partial(5, 0));
}
