use super::*;
use crate::bundle::recording_manifest::{ControllerPollWord, PollReplayFormat};
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: super::super::event::ClockPoint {
            domain: pad::CLOCK.into(),
            tick,
        },
        frame: 4,
        payload,
    }
}

fn window() -> Vec<EventEnvelope> {
    let mut block = Vec::from(*b"EIB1");
    block.extend(145u16.to_le_bytes());
    block.extend(1u16.to_le_bytes());
    block.extend(37u64.to_le_bytes());
    block.extend(13u64.to_le_bytes());
    let mut cells = [0u32; 145];
    cells[6] = 1;
    cells[7] = 0x90;
    cells[11..14].fill(32);
    cells[144] = 1;
    for c in cells {
        block.extend(c.to_le_bytes())
    }
    let raw = "0014000000000000000000000000000000000000";
    vec![
        event("frame_boundary", 4, json!({})),
        event(
            cpu::FENCE,
            12,
            json!({"ordinal":37,"epoch":2,"closing":false}),
        ),
        event(
            pad::FENCE,
            12,
            json!({"ordinal":0,"epoch":2,"next_cpu_ordinal":37,"closing":false}),
        ),
        event(
            cpu::CPU,
            13,
            json!({"ordinal":37,"epoch":2,"rows":1,"block_hex":hex::encode(block)}),
        ),
        event(
            pad::REPORT,
            13,
            json!({"ordinal":0,"epoch":2,"next_cpu_ordinal":38,"transfer":0,"length":1,"native":raw,"applied":raw,"replayed":false}),
        ),
        event(
            pad::FENCE,
            14,
            json!({"ordinal":1,"epoch":2,"next_cpu_ordinal":38,"closing":true}),
        ),
        event(
            cpu::FENCE,
            14,
            json!({"ordinal":38,"epoch":2,"closing":true}),
        ),
        event("frame_completed", 5, json!({})),
    ]
}
fn check(rows: &[EventEnvelope], plan: Option<&ControllerPollReplay>) -> Result<Evidence> {
    let mut c = Checker::new(4, 5, true, plan);
    for e in rows {
        c.observe(e)?;
    }
    c.finish()
}
#[test]
fn reports_require_real_cpu_frontier_and_counted_native_fields() {
    let rows = window();
    let proof = check(&rows, None).unwrap();
    assert_eq!(
        (proof.first_cpu, proof.end_cpu, proof.start, proof.end),
        (37, 38, 0, 1)
    );
    for (i, k, v) in [
        (4, "next_cpu_ordinal", json!(37)),
        (4, "epoch", json!(1)),
        (4, "ordinal", json!(1)),
        (4, "transfer", json!(1)),
        (4, "length", json!(21)),
        (3, "rows", json!(2)),
        (5, "ordinal", json!(0)),
        (5, "closing", json!(false)),
        (
            4,
            "native",
            json!("0014000100000000000000000000000000000000"),
        ),
    ] {
        let mut wrong = rows.clone();
        wrong[i].payload[k] = v;
        assert!(check(&wrong, None).is_err());
    }
    let mut missing = rows.clone();
    missing.remove(4);
    assert!(check(&missing, None).is_err());
    let mut backward = rows;
    backward[4].clock.tick = 12;
    assert!(check(&backward, None).is_err());
}
#[test]
fn short_control_validates_full_native_and_applied_report() {
    let mut rows = window();
    let plan = ControllerPollReplay {
        format: PollReplayFormat::XboxXidV1,
        entries: vec![ControllerPollWord {
            selector: 1,
            controller_word: 0xa5,
            xid_controls: Some([0x80; 16]),
        }],
    };
    rows[4].payload["applied"] = json!(hex::encode(pad::report(&plan.entries[0]).unwrap().2));
    rows[4].payload["replayed"] = json!(true);
    assert_eq!(check(&rows, Some(&plan)).unwrap().replayed, 1);
    rows[4].payload["applied"] = json!("0014a50080808080808080808080808080808081");
    assert!(check(&rows, Some(&plan)).is_err());
}

#[test]
fn empty_second_field_retains_absolute_counters_and_partition_independent_hashes() {
    let rows = window();
    let mut tail = vec![
        event("frame_boundary", 5, json!({})),
        event(
            pad::FRAME_FENCE,
            14,
            json!({"ordinal":38,"epoch":2,"closing":false}),
        ),
        event(
            pad::FENCE,
            14,
            json!({"ordinal":1,"next_cpu_ordinal":38,"epoch":2,"closing":false}),
        ),
        event(
            pad::FENCE,
            14,
            json!({"ordinal":1,"next_cpu_ordinal":38,"epoch":2,"closing":true}),
        ),
        event(
            pad::FRAME_FENCE,
            14,
            json!({"ordinal":38,"epoch":2,"closing":true}),
        ),
        event("frame_completed", 6, json!({})),
    ];
    for row in &mut tail {
        row.frame = 5;
    }
    let first = check(&rows, None).unwrap();
    let mut second = Checker::new(5, 6, false, None);
    for row in &tail {
        second.observe(row).unwrap();
    }
    let second = second.finish().unwrap();
    let mut whole = Checker::new(4, 6, true, None);
    for row in rows[..6]
        .iter()
        .chain(&rows[7..])
        .chain(&tail[..1])
        .chain(&tail[2..4])
    {
        whole.observe(row).unwrap();
    }
    let mut close = tail[4].clone();
    close.class = cpu::FENCE.into();
    whole.observe(&close).unwrap();
    whole.observe(&tail[5]).unwrap();
    let proof = whole.finish().unwrap();
    assert_eq!(proof.fields, [first.fields, second.fields].concat());
    assert_eq!(
        (proof.start, proof.end, proof.first_cpu, proof.end_cpu),
        (0, 1, 37, 38)
    );
}
