use super::super::event::ClockPoint;
use super::*;
use serde_json::{json, Value};
const BOOT: u32 = 0xbfc00000;
const VECTOR: u32 = 0xbfc00180;
fn e(id: &str, t: u64, p: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: id.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: "psx.cpu_clock".into(),
            tick: t,
        },
        frame: 0,
        payload: p,
    }
}
#[allow(
    clippy::too_many_arguments,
    reason = "one synthetic CPU dispatch in native wire order"
)]
fn cpu(
    ord: u64,
    t: u64,
    pc: u32,
    next: u32,
    op: u32,
    sr: u32,
    cause: u32,
    epc: u32,
) -> EventEnvelope {
    let mut p = json!({"ordinal":ord,"epoch":3,"pc":pc,"next_pc":next,"branch_delay":0,"opcode":op,"sr":sr,"cause":cause,"epc":epc});
    for g in 0..32 {
        p[format!("gpr{g}")] = json!(0);
    }
    e(CPU, t, p)
}
fn fences(ord: u64, count: u64, tick: u64, closing: bool) -> Vec<EventEnvelope> {
    let a = e(
        CPU_FENCE,
        tick,
        json!({"ordinal":ord,"epoch":3,"closing":closing}),
    );
    let b = e(
        FENCE,
        tick,
        json!({"count":count,"next_cpu_ordinal":ord,"epoch":3,"closing":closing}),
    );
    if closing {
        vec![b, a, e("frame_completed", 0, json!({}))]
    } else {
        vec![e("frame_boundary", 0, json!({})), a, b]
    }
}
#[allow(
    clippy::too_many_arguments,
    reason = "one native COP0 transition in wire order"
)]
fn transition(
    kind: u32,
    i: u64,
    ord: u64,
    pc: u32,
    next: u32,
    op: u32,
    fetch: u64,
    t: u64,
    code: u32,
    sr: u32,
    after: u32,
    epc: u32,
    cause: u32,
    handler: u32,
) -> EventEnvelope {
    e(
        EVENT,
        t,
        json!({"index":i,"epoch":3,"next_cpu_ordinal":ord,"kind":kind,"pc":pc,"next_pc":next,"opcode":op,"branch_delay":0,"sr_before":sr,"sr_after":after,"epc":epc,"cause":cause,"tar":0,"bad_address":0,"code":code,"handler":handler,"tick":t,"fetch_tick":fetch}),
    )
}
fn probe(rows: &[EventEnvelope], origin: RecordingOrigin) -> Result<Interval> {
    let mut obs = Observed::default();
    for (i, e) in rows.iter().enumerate() {
        let mut e = e.clone();
        e.sequence = i as u64;
        obs.observe(&e, None)?;
    }
    obs.result(origin)
}
fn entry_window() -> Vec<EventEnvelope> {
    let mut rows = fences(0, 0, 0, false);
    rows.push(cpu(0, 0, BOOT, BOOT + 4, 12, 0x400001, 0, 0));
    rows.push(transition(
        0,
        0,
        1,
        BOOT,
        BOOT + 4,
        12,
        0,
        3,
        8,
        0x400001,
        0x400004,
        BOOT,
        32,
        VECTOR,
    ));
    rows.extend(fences(1, 1, 3, true));
    rows
}
fn handler_window() -> Vec<EventEnvelope> {
    let mut rows = fences(1, 1, 3, false);
    rows.push(cpu(
        1,
        4,
        VECTOR,
        VECTOR + 4,
        0x42000010,
        0x400004,
        32,
        BOOT,
    ));
    rows.push(transition(
        3,
        1,
        2,
        VECTOR,
        VECTOR + 4,
        0x42000010,
        4,
        5,
        0,
        0x400004,
        0x400001,
        BOOT,
        32,
        0,
    ));
    rows.extend(fences(2, 2, 7, true));
    rows
}
#[test]
fn exception_join_proves_handler_and_leaves_rfe_next_pc_pending() {
    let mut l = probe(&entry_window(), RecordingOrigin::ResetRelease).unwrap();
    let right = probe(&handler_window(), RecordingOrigin::NextFrameBoundary).unwrap();
    assert!(l.trailing_destination.is_some());
    l.extend(right).unwrap();
    assert_eq!((l.instruction_exceptions, l.rfes), (1, 1));
    assert_eq!(
        l.trailing_destination.unwrap().position.pipeline.pc,
        VECTOR + 4
    );
    let mut l = probe(&entry_window(), RecordingOrigin::ResetRelease).unwrap();
    let mut shifted = handler_window();
    shifted[3].payload["pc"] = json!(VECTOR + 8);
    shifted[4].payload["pc"] = json!(VECTOR + 8);
    let wrong = probe(&shifted, RecordingOrigin::NextFrameBoundary).unwrap();
    assert!(l
        .extend(wrong)
        .unwrap_err()
        .to_string()
        .contains("continuation"));
}
#[test]
fn refuses_wrong_synchronous_code_owner_cause_mask_and_count() {
    for (field, value) in [
        ("code", 9),
        ("pc", BOOT + 4),
        ("fetch_tick", 1),
        ("sr_after", 0),
        ("cause", 0x10000020),
        ("epc", BOOT + 4),
        ("handler", 0x80000080),
        ("tar", 4),
        ("index", 1),
    ] {
        let mut rows = entry_window();
        rows[4].payload[field] = json!(value);
        assert!(
            probe(&rows, RecordingOrigin::ResetRelease).is_err(),
            "{field}"
        );
    }
    let mut rows = entry_window();
    rows.remove(4);
    rows[4].payload["count"] = json!(0);
    assert!(probe(&rows, RecordingOrigin::ResetRelease)
        .unwrap_err()
        .to_string()
        .contains("lacks native transition"));
}
#[test]
fn preempting_irq_fetched_word_and_unfetched_address_error_have_no_opcode_owner() {
    let mut past = probe(&handler_window(), RecordingOrigin::NextFrameBoundary).unwrap();
    let mut rows = fences(2, 2, 7, false);
    let mut irq = transition(
        1,
        2,
        2,
        VECTOR + 4,
        VECTOR + 8,
        0x24080001,
        7,
        8,
        0,
        0x400101,
        0x400104,
        VECTOR + 4,
        0x10000100,
        VECTOR,
    );
    rows.push(irq.clone());
    rows.extend(fences(2, 3, 8, true));
    let irq_span = probe(&rows, RecordingOrigin::NextFrameBoundary).unwrap();
    assert_eq!(irq_span.interrupts, 1);
    let mut wrong = past;
    assert!(wrong.extend(irq_span).is_err()); // IRQ mask differs from RFE's restored SR.
    past.trailing_destination.as_mut().unwrap().position.sr = 0x400101;
    past.extend(irq_span).unwrap();
    irq.payload["sr_before"] = json!(0x400100);
    rows[3] = irq;
    assert!(probe(&rows, RecordingOrigin::NextFrameBoundary).is_err());
    let bad = BOOT + 3;
    let mut fault = transition(
        2,
        2,
        2,
        bad,
        bad + 4,
        0,
        0,
        7,
        4,
        0x400001,
        0x400004,
        bad,
        16,
        VECTOR,
    );
    fault.payload["bad_address"] = json!(bad);
    rows[3] = fault;
    let valid = probe(&rows, RecordingOrigin::NextFrameBoundary).unwrap();
    assert_eq!(valid.fetch_faults, 1);
    rows[3].payload["opcode"] = json!(1);
    assert!(probe(&rows, RecordingOrigin::NextFrameBoundary).is_err());
}
#[test]
fn exact_native_decoder_classifies_alu_address_reserved_coprocessor_and_rfe() {
    for (op, sr, a, b, want) in [
        (0x21090001, 0, 0x7fffffff, 0, Some(Effect::Entry(12))),
        (0x21090001, 0, 10, 0, None),
        (
            0x8d090000,
            0,
            0xa0000001,
            0,
            Some(Effect::Address(4, 0xa0000001)),
        ),
        (
            0xad090000,
            0,
            0xa0000001,
            0,
            Some(Effect::Address(5, 0xa0000001)),
        ),
        (0x48000000, 0, 0, 0, Some(Effect::Entry(11))),
        (0xc8000000, 0, 1, 0, Some(Effect::Address(4, 1))),
        (0x42000030, 0, 0, 0, Some(Effect::Rfe)),
        (0x42000001, 0, 0, 0, Some(Effect::Entry(10))),
        (0x40001800, 0, 0, 0, None),
    ] {
        assert_eq!(decode::effect(op, sr, a, b), want, "{op:08x}");
    }
}

#[test]
fn interrupt_in_delay_slot_uses_the_preceding_unsigned_jump_target_across_windows() {
    let mut branch = fences(5, 0, 2, false);
    branch.push(cpu(5, 3, BOOT, BOOT + 4, 0x08000040, 0x400101, 0x100, 0));
    branch.extend(fences(6, 0, 4, true));
    let prefix = probe(&branch, RecordingOrigin::NextFrameBoundary).unwrap();
    let mut second = fences(6, 0, 4, false);
    let target = 0xb0000100;
    let mut irq = transition(
        1,
        0,
        6,
        BOOT + 4,
        target,
        0,
        4,
        5,
        0,
        0x400101,
        0x400104,
        BOOT,
        0xc0000100,
        VECTOR,
    );
    irq.payload["branch_delay"] = json!(3);
    irq.payload["tar"] = json!(target);
    second.push(irq);
    second.extend(fences(6, 1, 6, true));
    for target_offset in [0, 4] {
        let mut joined = prefix;
        second[3].payload["tar"] = json!(target + target_offset);
        second[3].payload["next_pc"] = json!(target + target_offset);
        let suffix = probe(&second, RecordingOrigin::NextFrameBoundary).unwrap();
        assert_eq!(joined.extend(suffix).is_ok(), target_offset == 0);
    }
}
