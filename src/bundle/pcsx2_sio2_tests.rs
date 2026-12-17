use super::*;
use crate::bundle::cpu_controller_interval::Checker;
use crate::bundle::event::{ClockPoint, EventEnvelope};
use serde_json::{json, Value};

fn event(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: class.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: CLOCK.into(),
            tick,
        },
        frame: 4,
        payload,
    }
}

fn sample() -> Vec<EventEnvelope> {
    let mut block = Vec::from(*b"EIB1");
    block.extend(292u16.to_le_bytes());
    block.extend(1u16.to_le_bytes());
    block.extend(0u64.to_le_bytes());
    block.extend(26u64.to_le_bytes());
    block.resize(24 + 292 * 4, 0);
    let cpu = |n, c| json!({"epoch":2,"ordinal":n,"closing":c});
    let pad = |n, next, c| json!({"epoch":2,"ordinal":n,"next_cpu_ordinal":next,"closing":c});
    vec![
        event("frame_boundary", 4, json!({})),
        event(cpu::FENCE, 25, cpu(0, false)),
        event(FENCE, 25, pad(0, 0, false)),
        event(
            cpu::CPU,
            26,
            json!({"epoch":2,"ordinal":0,"rows":1,"block_hex":hex::encode(block)}),
        ),
        event(
            READ,
            27,
            json!({"epoch":2,"ordinal":0,"next_cpu_ordinal":1,"iop_cycle":1u64<<40,
            "port":0,"slot":0,"command":0x42,"mode":0x41,"tx_bytes":5,"via_dma":false,
            "native_word":65535,"applied_word":65535,"supplied_word":0,"replayed":false}),
        ),
        event(FENCE, 30, pad(1, 1, true)),
        event(cpu::FENCE, 30, cpu(1, true)),
        event("frame_completed", 5, json!({})),
    ]
}

fn verify(events: &[EventEnvelope]) -> Result<()> {
    let mut c = Checker::sio2(4, 5, true, None);
    for e in events {
        c.observe(e)?;
    }
    c.finish()?;
    Ok(())
}

#[test]
fn checks_complete_block_before_publication_and_independent_response_count() {
    verify(&sample()).unwrap();
    for (index, key, value) in [
        (4, "next_cpu_ordinal", 0),
        (5, "ordinal", 2),
        (4, "applied_word", 0),
        (4, "mode", 0xff),
        (4, "tx_bytes", 4),
    ] {
        let mut altered = sample();
        altered[index].payload[key] = json!(value);
        assert!(verify(&altered).is_err());
    }
    let mut altered = sample();
    altered.swap(3, 4);
    assert!(verify(&altered).is_err());
}
