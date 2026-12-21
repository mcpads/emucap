use super::*;
use crate::bundle::event::ClockPoint;
use serde_json::json;

fn fence() -> EventEnvelope {
    EventEnvelope {
        sequence: 1,
        class: FENCE.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: "saturn.sound_m68k_cycle".into(),
            tick: 99,
        },
        frame: 3,
        payload: json!({"epoch":2,"ordinal":8,"closing":false,"enabled":true,"stopped":true,
                        "reset_pending":false,"enables":1,"disables":0,"resets":1}),
    }
}

#[test]
fn prior_field_requires_identical_restored_epoch_clock_and_power() {
    let event = fence();
    let previous = Position {
        ordinal: 8,
        tick: 99,
        epoch: 2,
        power: serde_json::from_value(event.payload.clone()).unwrap(),
    };
    for (key, val) in [
        ("epoch", json!(3)),
        ("ordinal", json!(7)),
        ("resets", json!(2)),
        ("stopped", json!(false)),
        ("reset_pending", json!(true)),
    ] {
        let mut changed = fence();
        changed.payload[key] = val;
        let mut fields = Fields::new(3, Some(previous));
        fields.phase = Phase::Opening;
        assert!(fields.observe(&changed, 0, None, None).is_err());
    }
    let mut fields = Fields::new(3, Some(previous));
    fields.phase = Phase::Opening;
    let mut later = fence();
    later.clock.tick += 1;
    assert!(fields.observe(&later, 0, None, None).is_err());
    fields.observe(&event, 0, None, None).unwrap();
}

#[test]
fn an_enabled_68000_may_dispatch_after_an_irq_wakes_stop() {
    let mut fields = Fields::new(3, None);
    fields.phase = Phase::Opening;
    fields.observe(&fence(), 0, None, None).unwrap();
    let mut end = fence();
    end.payload["ordinal"] = json!(9);
    end.payload["closing"] = json!(true);
    end.payload["stopped"] = json!(false);
    end.clock.tick += 10;
    fields.observe(&end, 9, Some(2), None).unwrap();
}
