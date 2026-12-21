use super::*;
use crate::bundle::event::ClockPoint;
use serde_json::{json, Value};

fn event(tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: String::new(),
        contract_sha256: String::new(),
        frame: 1,
        clock: ClockPoint {
            domain: "md.scheduler_master_frontier".into(),
            tick,
        },
        payload,
    }
}

fn fence(closing: bool, a: u64, z: u64, tick: u64) -> EventEnvelope {
    event(
        tick * 7,
        json!({"ordinal":a+z,"closing":closing,"m68k_ordinal":a,"m68k_tick":tick,
        "z80_ordinal":z,"z80_tick":9000,"halt_refreshes":3,"irq_entries":2,
        "reset_asserted":false,"bus_requested":false,"halted":false}),
    )
}

fn row(cpu: u8, ordinal: u64, local: u64) -> EventEnvelope {
    event(
        700,
        json!({"ordinal":ordinal,"cpu_id":cpu,"local_ordinal":local,
        "cpu_tick": if cpu == 0 { 97 } else { 9000 }, "pc":0,"opcode":3,
        "state_le":"00".repeat(if cpu == 0 { 74 } else { 31 })}),
    )
}

#[test]
fn same_frontier_preserves_callback_order_and_incomparable_local_clocks() {
    let mut observed = ObservedMdScheduler::default();
    observed.observe(&fence(false, 50, 38, 95), true).unwrap();
    observed.observe(&row(1, 88, 38), false).unwrap();
    observed.observe(&row(0, 89, 50), false).unwrap();
    observed.observe(&fence(true, 51, 39, 101), true).unwrap();
    assert!(observed.interval().is_some());
}

#[test]
fn local_gaps_invalid_state_and_changed_lane_fences_fail_closed() {
    for case in 0..5 {
        let mut observed = ObservedMdScheduler::default();
        observed.observe(&fence(false, 50, 38, 95), true).unwrap();
        let mut r = row(1, 88, 38);
        match case {
            0 => r.payload["local_ordinal"] = json!(39),
            1 => r.payload["state_le"] = json!("11".repeat(31)),
            2 => r.clock.tick = 699,
            3 => r.payload["cpu_tick"] = json!(8950),
            _ => {
                observed.observe(&r, false).unwrap();
                assert!(observed.observe(&fence(true, 51, 38, 101), true).is_err());
                continue;
            }
        }
        assert!(observed.observe(&r, false).is_err());
    }
}

#[test]
fn sound_catchup_preserves_actual_active_main_owner() {
    let mut observed = ObservedMdScheduler::default();
    observed.observe(&fence(false, 50, 38, 95), true).unwrap();
    observed.observe(&row(0, 88, 50), false).unwrap();
    observed.observe(&row(1, 89, 38), false).unwrap();
    assert_eq!(observed.bus.owner, Some((50, 0, 3)));
    let mut read = event(
        700,
        json!({"epoch":1,"ordinal":6,"next_scheduler_ordinal":90,
        "owner_ordinal":50,"m68k_tick":100,"pc":0,"opcode":3,"address":0xa11100,
        "data":0x7f00,"kind":0,"width":2,"before":6,"after":6}),
    );
    observed.bus.cursor = Some((6, 6));
    observed.bus.access(&read, 90, None).unwrap();
    read.payload["ordinal"] = json!(7);
    read.payload["owner_ordinal"] = json!(89);
    assert!(observed.bus.access(&read, 90, None).is_err());
    read.payload["owner_ordinal"] = json!(50);
    read.payload["address"] = json!(0xa11103);
    assert!(observed.bus.access(&read, 90, None).is_err());
}
