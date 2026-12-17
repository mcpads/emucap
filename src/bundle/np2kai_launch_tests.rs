use super::*;
use crate::bundle::event::ClockPoint;
use serde_json::json;

#[test]
fn reset_requires_the_platform_cs_base_zero_work_and_a_serviced_opcode() {
    let first = EventEnvelope {
        sequence: 2,
        class: CPU.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: CLOCK.into(),
            tick: 0,
        },
        frame: 0,
        payload: json!({"ordinal":0,"pc":0xffff0,"cs":0xf000,"cs_base":0xf0000,"eip":0xfff0,"fetched_mask":31}),
    };
    check_first(&first).unwrap();
    for (field, value) in [
        ("pc", 0xfffffff0_u64),
        ("cs_base", 0xffff0000),
        ("eip", 0),
        ("cs", 0),
        ("ordinal", 1),
        ("fetched_mask", 30),
    ] {
        let mut inconsistent = first.clone();
        inconsistent.payload[field] = json!(value);
        assert!(check_first(&inconsistent).is_err(), "{field}");
    }
    let mut late = first;
    late.clock.tick = 1;
    assert!(check_first(&late).is_err());
}

#[test]
fn only_a_populated_launch_interval_can_close() {
    let mut fence = EventEnvelope {
        sequence: 1,
        class: FENCE.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: CLOCK.into(),
            tick: 0,
        },
        frame: 0,
        payload: json!({"ordinal":0,"epoch":3,"entry_pc":0xffff0,"initial_partial_frame":true}),
    };
    check_fence(&fence, false, false).unwrap();
    assert!(check_fence(&fence, true, true).is_err());
    fence.payload["initial_partial_frame"] = json!(false);
    assert!(check_fence(&fence, true, false).is_err());
    check_fence(&fence, true, true).unwrap();
}
