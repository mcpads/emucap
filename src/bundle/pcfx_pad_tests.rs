use super::*;
use serde_json::{json, Value};

fn edge(class: &str, frame: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        frame,
        class: class.into(),
        contract_sha256: String::new(),
        clock: super::super::event::ClockPoint {
            domain: "pcfx.pad_transfer_clock".into(),
            tick: 7,
        },
        payload,
    }
}

#[test]
fn a_scheduler_publication_can_cross_a_cpu_empty_field_and_supply_a_later_byte() {
    let inherited = 0xf000_9200u32;
    let applied = 0xf000_4000u32;
    let profile = Profile {
        plan: None,
        saved: Some((u64::from(inherited), true)),
    };
    let cpu = |closing| json!({"epoch":3,"ordinal":0,"closing":closing});
    let f = |p: u64, r: u64, word: u32, ready: bool, closing: bool| json!({"epoch":3,"ordinal":p+r,"publications":p,"reads":r,"next_cpu_ordinal":0,"latch_word":word,"ready":ready,"closing":closing});
    let mut events = vec![
        edge("frame_boundary", 7, json!({})),
        edge(master::FENCE, 7, cpu(false)),
        edge(FENCE, 7, f(0, 0, inherited, true, false)),
        edge(
            EVENT,
            7,
            json!({"epoch":3,"index":0,"next_cpu_ordinal":0,"kind":0,"width":0,"address":0,"native_word":applied,"applied_word":applied,"supplied_word":0,"value":0,"ready_before":true,"replayed":false}),
        ),
        edge("frame_completed", 7, json!({})),
        edge("frame_boundary", 8, json!({})),
        edge(
            EVENT,
            8,
            json!({"epoch":3,"index":1,"next_cpu_ordinal":0,"kind":1,"width":1,"address":65,"native_word":applied,"applied_word":applied,"supplied_word":0,"value":64,"ready_before":true,"replayed":false}),
        ),
        edge(FENCE, 8, f(1, 1, applied, false, true)),
        edge(master::FENCE, 8, cpu(true)),
        edge("frame_completed", 8, json!({})),
    ];
    let read = |events: &[EventEnvelope]| -> Result<Interval> {
        let mut state = Observed::default();
        for e in events {
            state.observe(e, &profile, None)?;
        }
        state.result(&profile)
    };
    let interval = read(&events).unwrap();
    assert_eq!(interval.closing.next_cpu_ordinal, 0);
    assert_eq!(
        (interval.closing.publications, interval.closing.reads),
        (1, 1)
    );
    events[6].frame = 7;
    assert!(read(&events).is_err());
    events[6].frame = 8;
    events[6].payload["next_cpu_ordinal"] = json!(1);
    assert!(read(&events).is_err());
    events[6].payload["next_cpu_ordinal"] = json!(0);
    events.remove(6);
    assert!(read(&events).is_err());
    events.remove(3);
    assert!(read(&events).is_err());
}
