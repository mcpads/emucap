use super::super::event::ClockPoint;
use super::*;
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: if class == CPU || class == CPU_FENCE {
                "mesen_main_cycle"
            } else {
                "gba.irq_master"
            }
            .into(),
            tick,
        },
        frame: 0,
        payload,
    }
}
fn fence(tick: u64, closing: bool, count: u64, fetches: u64, raw: &[u8]) -> EventEnvelope {
    event(
        FENCE,
        tick,
        json!({"count":count,"epoch":1,"fetches":fetches,"closing":closing,"rows_sha256":hex::encode(Sha256::digest(raw))}),
    )
}
fn cpu(
    tick: u64,
    ordinal: u64,
    pc: u32,
    opcode: u32,
    cpsr: u32,
    spsr: u32,
    lr: u32,
) -> EventEnvelope {
    event(
        CPU,
        tick,
        json!({"ordinal":ordinal,"epoch":1,"pc":pc,"opcode":opcode,"cpsr":cpsr,"spsr_irq":spsr,"r14_irq":lr}),
    )
}
fn encode(q: [u64; 4], d: [u32; 8], kind: u8) -> Vec<u8> {
    q.into_iter()
        .flat_map(u64::to_le_bytes)
        .chain(d.into_iter().flat_map(u32::to_le_bytes))
        .chain([kind])
        .collect()
}
// The accepted IRQ and LDM^ register/PC values use the managed VBlank witness.
fn sample() -> (Vec<EventEnvelope>, Vec<u8>) {
    let dest = 0x080000fc;
    let lr = dest + 4;
    let branch = 0xe12fff1e;
    let ldm = 0xe8dc8000;
    let mut raw = encode(
        [0, 20, 23, 1],
        [0x48, dest, 0x18, branch, 0x5f, 0xd2, 0x5f, lr],
        0,
    );
    raw.extend(encode(
        [1, 30, 40, 2],
        [0x080001c0, 0, dest, ldm, 0xd2, 0x5f, 0x5f, lr],
        1,
    ));
    let rows = vec![
        event("frame_boundary", 0, json!({})),
        event(
            CPU_FENCE,
            4,
            json!({"epoch":1,"closing":false,"native_count":0}),
        ),
        fence(4, false, 0, 0, &[]),
        cpu(10, 0, 0x48, branch, 0x5f, 0, 0),
        cpu(24, 1, 0x18, 0xea000020, 0xd2, 0x5f, lr),
        cpu(30, 2, 0x080001c0, ldm, 0xd2, 0x5f, lr),
        cpu(41, 3, dest, 0xe1a00000, 0x5f, 0x5f, lr),
        event(
            BLOCK,
            20,
            json!({"ordinal":0,"rows":2,"data":hex::encode(&raw)}),
        ),
        fence(50, true, 2, 4, &raw),
        event(CPU_FENCE, 50, json!({"epoch":1,"closing":true})),
        event("frame_completed", 50, json!({})),
    ];
    (rows, raw)
}
fn run(rows: &[EventEnvelope]) -> Result<Interval> {
    let mut obs = Observed::default();
    for e in rows {
        obs.observe(e, None)?;
    }
    obs.result(RecordingOrigin::LaunchFirstInstruction)
}
#[test]
fn accepts_actual_exception_shapes_and_destination_dma_delay() {
    let (rows, _) = sample();
    let span = run(&rows).unwrap();
    assert_eq!(
        (span.accepted, span.returned, span.closing.fetches),
        (1, 1, 4)
    );
}
#[test]
fn refuses_resealed_wrong_owner_or_omission_or_wrong_target() {
    let (rows, raw) = sample();
    for (offset, err) in [
        (24, "owner PC/opcode"),
        (40, "entry vector"),
        (65 + 48, "return owner"),
        (65 + 40, "destination dispatch"),
    ] {
        let mut copy = rows.clone();
        let mut forged = raw.clone();
        forged[offset] ^= 2;
        copy[7].payload["data"] = json!(hex::encode(&forged));
        copy[8] = fence(50, true, 2, 4, &forged);
        assert!(
            run(&copy).unwrap_err().to_string().contains(err),
            "{offset}"
        );
    }
    let mut copy = rows.clone();
    copy[7].payload = json!({"ordinal":0,"rows":1,"data":hex::encode(&raw[..ROW])});
    copy[8] = fence(50, true, 2, 4, &raw[..ROW]);
    assert!(run(&copy)
        .unwrap_err()
        .to_string()
        .contains("native transition or dispatch count"));
    let mut copy = rows;
    copy[8].payload["rows_sha256"] = json!("00".repeat(32));
    assert!(run(&copy)
        .unwrap_err()
        .to_string()
        .contains("raw row digest"));
}
#[test]
fn binds_immediate_reentry_to_same_owner_and_exact_restored_pc_flags_and_tick() {
    let (mut events, mut raw) = sample();
    let accept = encode(
        [2, 40, 46, 3],
        [
            0x080001c0, 0x080000fc, 0x18, 0xe8dc8000, 0x5f, 0xd2, 0x5f, 0x08000100,
        ],
        0,
    );
    raw.extend(accept);
    events[6] = cpu(47, 3, 0x18, 0xea000020, 0xd2, 0x5f, 0x08000100);
    events[7].payload = json!({"ordinal":0,"rows":3,"data":hex::encode(&raw)});
    events[8] = fence(50, true, 3, 4, &raw);
    assert_eq!(run(&events).unwrap().immediate_reentries, 1);
    raw[2 * ROW + 8] = 41;
    events[7].payload["data"] = json!(hex::encode(&raw));
    events[8] = fence(50, true, 3, 4, &raw);
    assert!(run(&events)
        .unwrap_err()
        .to_string()
        .contains("immediate reentry"));
}
#[test]
fn rejects_unobserved_successor_relabelled_epoch_and_discontinuous_seam() {
    let (mut rows, _) = sample();
    rows.remove(6);
    rows[7].payload["fetches"] = json!(3);
    assert!(run(&rows)
        .unwrap_err()
        .to_string()
        .contains("outside recorded dispatches"));
    let (mut rows, _) = sample();
    rows[8].payload["epoch"] = json!(2);
    assert!(run(&rows).unwrap_err().to_string().contains("epoch"));
    let (rows, _) = sample();
    let full = run(&rows).unwrap();
    let mut total = full.start();
    total.extend(full).unwrap();
    assert!(total.extend(full).is_err());
}

#[test]
fn checks_return_instruction_predicate_even_when_archive_opcode_fields_agree() {
    let (mut rows, mut raw) = sample();
    // Condition NV is never executed. Forge the owner consistently with its transition.
    let never = 0xf8dc8000u32;
    rows[5].payload["opcode"] = json!(never);
    raw[ROW + 44..ROW + 48].copy_from_slice(&never.to_le_bytes());
    rows[7].payload["data"] = json!(hex::encode(&raw));
    rows[8] = fence(50, true, 2, 4, &raw);
    assert!(run(&rows).unwrap_err().to_string().contains("return owner"));
    assert!(!condition_passes(0x18dc8000, 1 << 30));
    assert!(condition_passes(0x18dc8000, 0));
}

#[test]
fn rejects_coforged_subs_destination_and_successor_even_with_rotated_immediates() {
    let (mut rows, mut raw) = sample();
    for op in [0xe25ef004u32, 0xe25eff01] {
        // Both encode immediate 4.
        rows[5].payload["opcode"] = json!(op);
        raw[ROW + 44..ROW + 48].copy_from_slice(&op.to_le_bytes());
        rows[7].payload["data"] = json!(hex::encode(&raw));
        rows[8] = fence(50, true, 2, 4, &raw);
        run(&rows).unwrap();
    }
    let wrong = 0x08000100u32;
    rows[6].payload["pc"] = json!(wrong);
    raw[ROW + 40..ROW + 44].copy_from_slice(&wrong.to_le_bytes());
    rows[7].payload["data"] = json!(hex::encode(&raw));
    rows[8] = fence(50, true, 2, 4, &raw);
    assert!(run(&rows)
        .unwrap_err()
        .to_string()
        .contains("SUBS destination"));
}

#[test]
fn cold_origin_requires_zero_independent_cpu_fence_even_if_both_debugger_counts_are_shifted() {
    let (mut rows, _) = sample();
    rows[1].payload["native_count"] = json!(20);
    rows[9].payload["native_count"] = json!(24);
    assert!(run(&rows)
        .unwrap_err()
        .to_string()
        .contains("invalid first launch counts"));
}

#[test]
fn arm7_empty_ldm_restores_cpsr_but_nonempty_list_without_pc_does_not() {
    let (mut rows, mut raw) = sample();
    for (opcode, valid) in [
        (0xe8fc0000u32, true),
        (0xe8fc0001, false),
        (0xe8bc0000, false),
        (0xe8ec0000, false),
    ] {
        rows[5].payload["opcode"] = json!(opcode);
        raw[ROW + 44..ROW + 48].copy_from_slice(&opcode.to_le_bytes());
        rows[7].payload["data"] = json!(hex::encode(&raw));
        rows[8] = fence(50, true, 2, 4, &raw);
        let result = run(&rows);
        if valid {
            assert_eq!(result.unwrap().returned, 1);
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("return opcode differs"));
        }
    }
}
