use super::event::{ClockPoint, EventEnvelope};
use super::neogeo_scheduler::CLASS as OP;
use super::neogeo_transfer::{Ledger, CLASS};
use serde_json::{json, Value};
const U: u64 = u64::MAX;
fn event(id: &str, t: u64, p: Value) -> EventEnvelope {
    EventEnvelope {
        class: id.to_string(),
        payload: p,
        clock: ClockPoint {
            domain: "mame.neogeo.dispatch_order".into(),
            tick: t,
        },
        sequence: 0,
        frame: 1,
        contract_sha256: String::new(),
    }
}
fn fence(ord: u64, count: u64) -> EventEnvelope {
    event(
        "neogeo_scheduler_instruction_fence",
        ord,
        json!({"closing":false,"ordinal":ord,"latch_count":count}),
    )
}
fn cpu(lane: u64, ord: u64) -> EventEnvelope {
    event(
        OP,
        ord,
        json!({"ordinal":ord,"local_ordinal":ord+10,"cpu_tick":ord+20,"pc":ord+30,"opcode":ord+40,"cpu_id":lane}),
    )
}
fn t(seq: u64, actor: u64, op: u64, value: u64, origin: u64, apply: u64, d: u64) -> EventEnvelope {
    event(
        CLASS,
        100,
        json!({"channel":0,"sequence":seq,"actor":actor,"operation":op,"value":value,
        "submit_sequence":origin,"apply_sequence":apply,"actor_dispatch":d}),
    )
}
fn fixture() -> Vec<EventEnvelope> {
    vec![
        fence(90, 5),
        cpu(0, 90),
        cpu(1, 91),
        t(5, 1, 0, 42, 5, U, 90),
        t(6, 0, 1, 42, 5, 6, U),
        cpu(0, 92),
        t(7, 1, 0, 42, 7, U, 92),
        t(8, 0, 1, 42, 7, 8, U),
        fence(93, 9),
        cpu(1, 93),
        t(9, 2, 2, 42, 7, 8, 93),
        t(10, 2, 3, 0, U, 10, 93),
        t(11, 2, 2, 0, U, 10, 93),
    ]
}
#[test]
fn identical_submissions_are_distinguished_across_a_native_fence() {
    let rows = fixture();
    let run = |slice: &[EventEnvelope]| {
        let mut l = Ledger::default();
        for e in slice {
            l.observe(e)?;
        }
        anyhow::Ok(l.summary())
    };
    let proof = run(&rows).unwrap();
    assert_eq!(proof.guest_reads, [2, 0]);
    assert_eq!(proof.linked_guest_reads, [1, 0]);
    assert_eq!(proof.unread_submissions_replaced, [1, 0]);
    let inherited = run(&rows[8..]).unwrap();
    assert_eq!(inherited.linked_guest_reads, [0, 0]);
    for (index, key, value) in [
        (10, "submit_sequence", 5),
        (10, "apply_sequence", 6),
        (10, "actor_dispatch", 92),
        (3, "actor_dispatch", 91),
        (7, "submit_sequence", 5),
        (11, "submit_sequence", 7),
        (3, "actor", 2),
    ] {
        let mut bad = rows.clone();
        bad[index].payload[key] = json!(value);
        assert!(run(&bad).is_err(), "{key}");
    }
    let mut coforged = rows.clone();
    coforged[7].payload["submit_sequence"] = json!(5);
    coforged[10].payload["submit_sequence"] = json!(5);
    assert!(run(&coforged).is_err());
}
