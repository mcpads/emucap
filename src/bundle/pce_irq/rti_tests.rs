use super::*;
use crate::bundle::pce_irq::{Observed as Irqs, Selection};
use serde_json::{json, Value};

fn generate(interrupt: bool) -> Vec<EventEnvelope> {
    let mut rows = Vec::new();
    let mut push = |id: &str, tick: u64, mut p: Value| {
        p["epoch"] = json!(5);
        rows.push(serde_json::from_value(json!({"class":id,"sequence":rows.len(),"contract_sha256":"0".repeat(64),"clock":{"domain":CLOCK,"tick":tick},"frame":0,"payload":p})).unwrap());
    };
    push("frame_boundary", 0, json!({}));
    push(CPU_FENCE, 33, json!({"closing":false,"ordinal":0}));
    push(
        super::super::FENCE,
        33,
        json!({"closing":false,"accepted":0,"next_cpu_ordinal":0}),
    );
    push(
        FENCE,
        33,
        json!({"closing":false,"completed":0,"next_cpu_ordinal":0}),
    );
    push(
        CPU,
        33,
        json!({"ordinal":0,"opcode":64,"pc":0xe100,"physical":0x4100,"mpr7":2,"mpr1":248,"s":254,"p":25,"speed":1}),
    );
    push(
        EVENT,
        54,
        json!({"index":0,"cpu_ordinal":0,"next_cpu_ordinal":1,"start_tick":33,"end_tick":54,"pc":0xe100,"restored_pc":0xea00,"sp":254,"restored_sp":1,"p":25,"restored_p":0x3b,"popped_p":0x3b,"popped_lo":0,"popped_hi":0xea,"stack_mpr":248,"speed":1}),
    );
    let (tick, pc, sp, p) = if interrupt {
        push(
            super::super::EVENT,
            78,
            json!({"index":0,"next_cpu_ordinal":1,"start_tick":54,"end_tick":78,"pc":0xea00,"vector":0xfffa,"handler_pc":0xe800,"sp":1,"pushed_p":0x2b,"handler_sp":254,"handler_p":7,"stack_mpr":248,"vector_mpr":2,"speed":1}),
        );
        (78, 0xe800, 254, 7)
    } else {
        (54, 0xea00, 1, 0x3b)
    };
    push(
        CPU,
        tick,
        json!({"ordinal":1,"pc":pc,"s":sp,"p":p,"mpr1":248,"mpr7":2,"speed":1,"opcode":234,"physical":0x4000+(pc&8191)}),
    );
    push(
        FENCE,
        90,
        json!({"closing":true,"completed":1,"next_cpu_ordinal":2}),
    );
    push(
        super::super::FENCE,
        90,
        json!({"closing":true,"accepted":u64::from(interrupt),"next_cpu_ordinal":2}),
    );
    push(CPU_FENCE, 90, json!({"closing":true,"ordinal":2}));
    push("frame_completed", 0, json!({}));
    rows
}
fn check(rows: &[EventEnvelope]) -> Result<Interval> {
    let mut state = Irqs::default();
    for e in rows {
        state.observe_selected(Selection::IrqAndReturns, e, None)?;
    }
    Ok(state
        .result(RecordingOrigin::ResetRelease)?
        .returns
        .unwrap())
}

#[test]
fn matches_restored_cpu_through_direct_fetch_or_intervening_hardware_service() {
    for interrupt in [false, true] {
        let rows = generate(interrupt);
        let span = check(&rows).unwrap();
        assert_eq!((span.first_completed, span.end_completed), (0, 1));
        assert!(span.trailing_return.is_none());
        for (i, k, v) in [
            (4, "opcode", 0xea),
            (4, "physical", 0x8100),
            (5, "index", 1),
            (5, "cpu_ordinal", 1),
            (5, "next_cpu_ordinal", 2),
            (5, "start_tick", 32),
            (5, "speed", 0),
            (5, "end_tick", 55),
            (5, "sp", 1),
            (5, "p", 0),
            (5, "stack_mpr", 1),
            (5, "popped_p", 1),
            (5, "popped_hi", 1),
            (5, "popped_lo", 1),
            (5, "restored_sp", 2),
            (6, "pc", 0xe555),
        ] {
            let mut bad = rows.clone();
            bad[i].payload[k] = json!(v);
            assert!(check(&bad).is_err(), "accepted {i}/{k}");
        }
        for skip in [3, 4, 5, rows.len() - 4] {
            let mut bad = rows.clone();
            bad.remove(skip);
            assert!(check(&bad).is_err(), "accepted omitted row {skip}");
        }
        let mut epoch = rows.clone();
        epoch[5].payload["epoch"] = json!(6);
        assert!(check(&epoch).is_err());
    }
}

#[test]
fn terminal_return_checks_next_window_even_through_an_empty_window() {
    let mut rows = generate(false);
    rows.remove(6);
    for p in &mut rows[6..9] {
        if p.class == CPU_FENCE {
            p.payload["ordinal"] = json!(1)
        } else {
            p.payload["next_cpu_ordinal"] = json!(1)
        }
    }
    let mut span = check(&rows).unwrap();
    let prev = span.trailing_return.unwrap();
    span.extend(Interval::empty(1)).unwrap();
    assert_eq!(span.trailing_return, Some(prev));
    let mut next = Interval::empty(1);
    next.first_action = Some(Action {
        position: Position { pc: 0xdead, ..prev },
        irq: false,
    });
    assert!(span.extend(next).is_err());
    next.first_action = Some(Action {
        position: prev,
        irq: false,
    });
    span.extend(next).unwrap();
    assert!(span.trailing_return.is_none());
    assert!(span.extend(Interval::empty(3)).is_err());
}

#[test]
fn native_rti_capacity_and_epoch_zero_origin_are_independent_of_irq_count() {
    let rows = generate(false);
    let mut state = Irqs::default();
    for e in &rows[..5] {
        state
            .observe_selected(Selection::IrqAndReturns, e, None)
            .unwrap();
    }
    state.returns.as_mut().unwrap().count_in_frame = 32768;
    assert!(state
        .observe_selected(Selection::IrqAndReturns, &rows[5], None)
        .is_err());
    let mut shifted = rows;
    shifted[3].payload["completed"] = json!(2);
    shifted[5].payload["index"] = json!(2);
    shifted[7].payload["completed"] = json!(3);
    assert!(check(&shifted).is_err());
}
