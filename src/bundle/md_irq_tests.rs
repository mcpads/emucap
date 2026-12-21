use super::*;
use serde_json::{json, Value};

const STOPPED: u64 = 0x222;
const HANDLER: u64 = 0x300;
const STACK: u64 = 0xff8000;

/// One HBlank service entered from STOP, its two handler dispatches and the RTE back.
fn trial() -> Vec<EventEnvelope> {
    let mut rows = Vec::new();
    let mut emit = |class: &str, frame: u64, tick: u64, mut payload: Value| {
        payload["epoch"] = json!(2);
        let domain = if class.starts_with("frame_") {
            "frame"
        } else {
            CLOCK
        };
        rows.push(
            serde_json::from_value(
                json!({"sequence":rows.len(),"class":class,"contract_sha256":"a".repeat(64),
            "frame":frame, "clock":{"tick":tick,"domain":domain},"payload":payload}),
            )
            .unwrap(),
        );
    };
    let cpu = |ordinal: u64, pc: u64, opcode: u64, sr: u64, a7: u64| json!({"ordinal":ordinal,"pc":pc,"opcode":opcode,"sr":sr,"a7":a7});
    emit("frame_boundary", 2, 0, json!({}));
    emit(CPU_FENCE, 2, 100, json!({"ordinal":10,"closing":false}));
    emit(
        FENCE,
        2,
        100,
        json!({"next_cpu_ordinal":10,"accepted":5,"returns":6,"closing":false}),
    );
    emit(CPU, 2, 100, cpu(10, 0x21e, 0x4e72, 0x2000, STACK));
    emit(
        ACCEPTED,
        2,
        244,
        json!({"index":5,"next_cpu_ordinal":11,"start_tick":200,"end_tick":244,"level":4,"vector":28,
        "pc":STOPPED,"saved_sr":0x2000,"frame":STACK-6,"handler_pc":HANDLER,"handler_sr":0x2400}),
    );
    emit(CPU, 2, 244, cpu(11, HANDLER, 0x5281, 0x2400, STACK - 6));
    emit(CPU, 2, 252, cpu(12, HANDLER + 2, 0x4e73, 0x2400, STACK - 6));
    emit(
        RTE,
        2,
        272,
        json!({"index":6,"cpu_ordinal":12,"end_tick":272,"frame":STACK-6,"sr":0x2400,
        "restored_sr":0x2000,"return_pc":STOPPED}),
    );
    emit(CPU, 2, 272, cpu(13, STOPPED, 0x60fa, 0x2000, STACK));
    emit(
        FENCE,
        2,
        300,
        json!({"accepted":6,"returns":7,"next_cpu_ordinal":14,"closing":true}),
    );
    emit(CPU_FENCE, 2, 300, json!({"ordinal":14,"closing":true}));
    emit("frame_completed", 2, 0, json!({}));
    rows
}

fn check(events: &[EventEnvelope]) -> Result<(Interval, Vec<u8>)> {
    let mut observed = Observed::default();
    let mut hash = Sha256::new();
    for e in events {
        observed.observe(e, Some(&mut hash))?;
    }
    Ok((
        observed.result(RecordingOrigin::NextFrameBoundary)?,
        hash.finalize().to_vec(),
    ))
}

fn refused(change: impl FnOnce(&mut Vec<EventEnvelope>), reason: &str) {
    let mut events = trial();
    change(&mut events);
    for (sequence, event) in events.iter_mut().enumerate() {
        event.sequence = sequence as u64;
    }
    let error = check(&events).unwrap_err().to_string();
    assert!(error.contains(reason), "{error}");
}

#[test]
fn a_service_and_its_return_are_counted_between_both_fences() {
    let (interval, _) = check(&trial()).unwrap();
    assert_eq!(
        interval,
        Interval {
            first_accepted: 5,
            end_accepted: 6,
            first_return: 6,
            end_return: 7,
            levels: [0, 0, 0, 1, 0, 0, 0],
        }
    );
}

#[test]
fn the_handler_dispatch_must_show_the_vector_status_and_frame_of_the_service() {
    refused(
        |e| e[5].payload["pc"] = json!(HANDLER + 2),
        "state its interrupt service left",
    );
    refused(
        |e| e[5].payload["sr"] = json!(0x2600),
        "state its interrupt service left",
    );
    refused(
        |e| e[5].payload["a7"] = json!(STACK),
        "state its interrupt service left",
    );
}

#[test]
fn the_dispatch_after_rte_must_show_the_restored_status_and_address() {
    refused(
        |e| e[8].payload["pc"] = json!(STOPPED + 2),
        "state its interrupt service left",
    );
    refused(
        |e| e[7].payload["restored_sr"] = json!(0x2100),
        "state its interrupt service left",
    );
}

#[test]
fn an_rte_row_must_follow_its_own_dispatched_opcode() {
    refused(
        |e| e[6].payload["opcode"] = json!(0x4e75),
        "differs from its dispatched opcode",
    );
    refused(
        |e| e[7].payload["frame"] = json!(STACK),
        "differs from its dispatched opcode",
    );
    refused(
        |e| e[7].payload["cpu_ordinal"] = json!(11),
        "differs from its dispatched opcode",
    );
}

#[test]
fn omitted_services_and_inconsistent_levels_are_refused() {
    refused(
        |e| {
            e.remove(4);
        },
        "closing count or pending resume differs",
    );
    refused(
        |e| {
            e.remove(7);
        },
        "closing count or pending resume differs",
    );
    refused(
        |e| e[4].payload["index"] = json!(6),
        "index differs from independent count",
    );
    refused(
        |e| e[4].payload["next_cpu_ordinal"] = json!(12),
        "outside its next CPU dispatch",
    );
    refused(
        |e| e[4].payload["level"] = json!(6),
        "level, status, clock or address differs",
    );
    refused(
        |e| e[4].payload["start_tick"] = json!(210),
        "level, status, clock or address differs",
    );
}

#[test]
fn a_nested_interrupt_before_the_first_handler_dispatch_stacks_on_the_prior_frame() {
    let mut events = trial();
    let mut nested = events[4].clone();
    nested.clock.tick = 288;
    nested.payload = json!({"epoch":2,"index":6,"next_cpu_ordinal":11,"start_tick":244,"end_tick":288,"level":6,
        "vector":30,"pc":HANDLER,"saved_sr":0x2400,"frame":STACK-12,"handler_pc":0x320,"handler_sr":0x2600});
    events.insert(5, nested);
    events.truncate(6);
    let mut observed = Observed::default();
    for (sequence, event) in events.iter_mut().enumerate() {
        event.sequence = sequence as u64;
        observed.observe(event, None).unwrap();
    }
    let interval = observed.interval.unwrap();
    assert_eq!(
        (
            interval.end_accepted,
            interval.levels[3],
            interval.levels[5]
        ),
        (7, 1, 1)
    );
}

#[test]
fn the_stream_hash_ignores_the_native_epoch_only() {
    let (_, reference) = check(&trial()).unwrap();
    let mut events = trial();
    for event in &mut events {
        event.payload["epoch"] = json!(9);
    }
    assert_eq!(check(&events).unwrap().1, reference);
    events[4].payload["vector"] = json!(29);
    assert_ne!(check(&events).unwrap().1, reference);
}
