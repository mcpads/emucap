use super::{EventEnvelope, Selection};
use serde_json::json;

fn event(epoch: u64, ordinal: u64, delay_slot: bool) -> EventEnvelope {
    serde_json::from_value(json!({
        "sequence":0, "class":"saturn_master_instruction", "contract_sha256":"",
        "clock":{"domain":"saturn.master_sh2_cycle","tick":20}, "frame":1,
        "payload":{"ordinal":ordinal,"epoch":epoch,"pr":0,"sr":0,"delay_slot":delay_slot}
    }))
    .unwrap()
}

#[test]
fn actual_halfword_binds_static_delay_without_inventing_next_dispatch() {
    let branch = event(1, 10, false);
    let pc = 0x06002e00;
    let mut s = Selection::new(&branch, pc, 0xaffe, Some((3904, 0xa00e))).unwrap();
    assert_eq!(s.direct_target_pc, Some(pc));
    assert_eq!(s.delay_slot_pc, Some(pc + 2));
    assert_eq!(s.media_relation, "differs_from_ip");
    assert!(s.following.is_empty());
    assert!(Selection::new(&event(1, 11, true), pc + 2, 0x0009, None).is_err());
    assert!(s.observe(&event(2, 11, true), 11, pc + 2, 9).is_err());
    assert!(s.observe(&event(1, 12, true), 12, pc + 2, 9).is_err());
    s.observe(&event(1, 11, true), 11, pc + 2, 9).unwrap();
    assert_eq!(s.following.len(), 1);
}

#[test]
fn unmapped_code_retains_its_cpu_meaning_only() {
    let s = Selection::new(&event(1, 5, false), 0x0600_4800, 0x0009, None).unwrap();
    assert_eq!(s.media_relation, "outside_ip");
    assert_eq!(s.compared_file_offset, None);
    assert!(Selection::new(&event(1, 5, false), 0, 0xffff, None).is_err());
}
