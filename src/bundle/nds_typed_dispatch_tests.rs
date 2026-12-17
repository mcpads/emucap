use super::*;
use crate::bundle::event::ClockPoint;

fn native(cpu: u8, global: u64, local: u64, pc: u32, op: u16, lr: u32) -> EventEnvelope {
    EventEnvelope {
        class: "nds_scheduler_instruction".into(),
        sequence: global,
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: "desmume.dispatch_order".into(),
            tick: global,
        },
        frame: 0,
        payload: serde_json::json!({"cpu_id":cpu,"ordinal":global,"local_ordinal":local,"cpu_tick":local*2,
            "pc":pc,"opcode":op,"width":2,"r14":lr,"r15":pc+4,"cpsr":0x3f}),
    }
}

#[test]
fn thumb_call_checks_signed_high_displacement_and_ignores_other_cpu() {
    let mut selection = Selection::default();
    let pc = 0x0200_1000;
    selection
        .observe(&native(1, 8, 3, pc, 0xf7ff, 0), 8, pc)
        .unwrap();
    selection
        .observe(&native(0, 9, 4, pc + 2, 0xf801, pc + 4), 8, pc)
        .unwrap();
    assert!(selection.suffix.is_none());
    let wrong = native(1, 10, 4, pc + 2, 0xf801, pc + 4);
    assert!(selection.observe(&wrong, 8, pc).is_err());
    let right = native(1, 10, 4, pc + 2, 0xf801, pc + 4 - 4096);
    selection.observe(&right, 8, pc).unwrap();
    assert_eq!(selection.suffix.unwrap().global_ordinal, 10);
}

#[test]
fn armv5_encoding_does_not_expand_arm7tdmi() {
    let p = AnalysisPoint::arm(0x02000000, ProcessorMode::System);
    let clz = 0xe16f2f10u32.to_le_bytes();
    assert!(placed::<arm946e_s::Arm946EsArm>(&clz, p).is_ok());
    assert!(placed::<arm7tdmi::Arm7TdmiArm>(&clz, p).is_err());
    let mut e = native(0, 1, 0, 0x2000000, 0x4700, 0);
    e.payload["cpsr"] = serde_json::json!(0x1f);
    assert!(Row::read(&e).is_err());
}
