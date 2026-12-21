use super::event::{ClockPoint, EventEnvelope};
use super::neogeo_scheduler::{Observed, CLASS, LATCH};
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: "mame.neogeo.dispatch_order".into(),
            tick,
        },
        frame: 2,
        payload,
    }
}
fn endpoint(close: bool) -> EventEnvelope {
    let n = u64::from(close);
    event(
        "neogeo_scheduler_instruction_fence",
        43 + n,
        json!({"closing":close,"epoch":3,"ordinal":43+n,"m68k_ordinal":16+n,"m68k_tick":19+n,"m68k_epoch":3,"z80_ordinal":27,"z80_tick":7000,"z80_epoch":2,"latch_count":2+n,"halt_refreshes":19,"irq_entries":0,"nmi_entries":0,"resets":0,"external_halt":true,"external_reset":false,"instruction_halt":false}),
    )
}
fn marker(close: bool) -> EventEnvelope {
    let n = u64::from(close);
    event(
        "neogeo_sound_latch_fence",
        43 + n,
        json!({"closing":close,"epoch":3,"native_count":2+n,"next_ordinal":43+n}),
    )
}
fn stream() -> Vec<EventEnvelope> {
    vec![
        endpoint(false),
        marker(false),
        event(
            LATCH,
            43,
            json!({"epoch":3,"sequence":2,"next_ordinal":43,"channel":0,"actor":0,"operation":1,"value":90}),
        ),
        event(
            CLASS,
            43,
            json!({"epoch":3,"ordinal":43,"cpu_id":0,"local_ordinal":16,"cpu_tick":19,"pc":0x100800,"opcode":0x13fc,"state_le":"00".repeat(74)}),
        ),
        marker(true),
        endpoint(true),
    ]
}
fn valid(events: &[EventEnvelope]) -> bool {
    let mut state = Observed::default();
    events.iter().all(|e| state.observe(e, false).is_ok()) && state.interval().is_some()
}
#[test]
fn binds_each_local_counter_and_latch_order_independently_of_cpu_time_units() {
    let original = stream();
    assert!(valid(&original));
    for (i, key) in [
        (0, "m68k_ordinal"),
        (2, "sequence"),
        (2, "next_ordinal"),
        (2, "epoch"),
        (3, "local_ordinal"),
        (4, "native_count"),
        (5, "z80_ordinal"),
        (5, "z80_epoch"),
        (5, "m68k_epoch"),
    ] {
        let mut forged = original.clone();
        let value = forged[i].payload[key].as_u64().unwrap();
        forged[i].payload[key] = json!(value + 1);
        assert!(!valid(&forged), "{key}");
    }
    let mut shifted = original.clone();
    shifted.swap(2, 3);
    assert!(!valid(&shifted));
    let mut missing = original;
    missing.remove(2);
    assert!(!valid(&missing));
}

#[test]
fn latch_read_tracks_synchronized_application_and_clear() {
    let base = stream();
    let mut accepted = Observed::default();
    for field in &base[..3] {
        accepted.observe(field, false).unwrap();
    }
    let mut sample = base[2].clone();
    sample.payload["sequence"] = json!(3);
    sample.payload["operation"] = json!(0);
    sample.payload["value"] = json!(11);
    sample.payload["actor"] = json!(1);
    accepted.observe(&sample, false).unwrap(); // Write submitted, value still 90.
    sample.payload["sequence"] = json!(4);
    sample.payload["operation"] = json!(2);
    sample.payload["actor"] = json!(2);
    assert!(accepted.observe(&sample, false).is_err());
    sample.payload["value"] = json!(90);
    accepted.observe(&sample, false).unwrap();
    sample.payload["sequence"] = json!(5);
    sample.payload["operation"] = json!(1);
    sample.payload["value"] = json!(11);
    assert!(accepted.observe(&sample, false).is_err());
    sample.payload["actor"] = json!(0);
    accepted.observe(&sample, false).unwrap();
    sample.payload["sequence"] = json!(6);
    sample.payload["operation"] = json!(3);
    assert!(accepted.observe(&sample, false).is_err());
    sample.payload["value"] = json!(0);
    accepted.observe(&sample, false).unwrap();
}
