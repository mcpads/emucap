use super::*;
use crate::bundle::{
    event::EventEnvelope, gc_si::FRAME_FENCE, recording_manifest::ControllerPollWord,
    wii_acl_interval::Checker,
};
use serde_json::{json, Value};
fn row(class: &str, tick: u64, data: Value) -> EventEnvelope {
    serde_json::from_value(json!({"class":class,"frame":3,"sequence":0,"contract_sha256":"fixture","clock":{"domain":if matches!(class,FENCE|PUBLICATION){CLOCK}else{crate::bundle::dolphin_save_boundary::CLOCK},"tick":tick},"payload":data})).unwrap()
}
fn rows() -> Vec<EventEnvelope> {
    let fence = |closing, ordinal, source, pending| json!({"closing":closing,"ordinal":ordinal,"immediate":ordinal,"queued":0,"next_source_ordinal":source,"pending":pending,"dropped":0,"next_cpu_ordinal":17,"epoch":2});
    vec![
        row("frame_boundary", 3, json!({})),
        row(
            FRAME_FENCE,
            100,
            json!({"epoch":2,"ordinal":17,"closing":false}),
        ),
        row(FENCE, 100, fence(false, 4, 6, 2)),
        row(
            PUBLICATION,
            105,
            json!({"index":4,"next_cpu_ordinal":17,"epoch":2,"source_epoch":2,"source_tick":105,"source_ordinal":6,"inherited":false,"queued":false,"handle":256,"cid":65,"report_id":48,"guest_address":8192,"ios_request_address":4096,"endpoint":130,"native_report_hex":"a1306020","applied_report_hex":"a1306028","replayed":true,"supplied_word":2048}),
        ),
        row(FENCE, 110, fence(true, 5, 7, 2)),
        row(
            FRAME_FENCE,
            110,
            json!({"epoch":2,"ordinal":17,"closing":true}),
        ),
        row("frame_completed", 4, json!({})),
    ]
}
fn validate(rows: &[EventEnvelope]) -> anyhow::Result<()> {
    let plan = ControllerPollReplay {
        format: PollReplayFormat::WiiAclRemote1V1,
        entries: vec![ControllerPollWord {
            xid_controls: None,
            selector: 48,
            controller_word: 2048,
        }],
    };
    let mut c = Checker::new(3, 4, None, Some(&plan))?;
    for r in rows {
        c.observe(r)?;
    }
    let result = c.finish()?;
    assert_eq!(result.coordinates.replayed, 1);
    Ok(())
}
#[test]
fn delivery_preserves_nonbutton_bits_and_checks_source_and_cpu_counters() {
    let rows = rows();
    validate(&rows).unwrap();
    for (i, key, v) in [
        (3, "source_epoch", json!(1)),
        (3, "source_ordinal", json!(5)),
        (3, "source_tick", json!(111)),
        (3, "applied_report_hex", json!("a1306020")),
        (3, "applied_report_hex", json!("a1304028")),
        (3, "endpoint", json!(129)),
        (3, "next_cpu_ordinal", json!(18)),
        (3, "cid", json!(32)),
        (3, "queued", json!(true)),
        (4, "queued", json!(1)),
        (4, "pending", json!(1)),
        (4, "next_source_ordinal", json!(8)),
        (4, "dropped", json!(1)),
    ] {
        let mut bad = rows.clone();
        bad[i].payload[key] = v;
        assert!(validate(&bad).is_err(), "{i}/{key}");
    }
}

#[test]
fn distinct_field_windows_retain_saved_report_bytes_and_consumed_source_ordinals() {
    use crate::bundle::{
        wii_acl_queue::{SavedQueue, SavedReport},
        wii_acl_sources::{Field, Queue, Source},
    };
    let mut tag = vec![1, 48, 65, 0];
    for n in [4u64, 90, 3] {
        tag.extend(n.to_le_bytes());
    }
    let saved = SavedQueue {
        version: 2,
        offset: 0,
        count: 1,
        raw_sha256: "11".repeat(32),
        next_source_ordinal: 5,
        tags_le: hex::encode(tag),
        reports_le: "a1300008".into(),
    };
    let counts = |generated, pending, immediate, queued| Counts {
        next_source_ordinal: generated,
        pending,
        immediate,
        queued,
        dropped: 0,
    };
    let source = |ordinal, tick, inherited, queued| Source {
        report: SavedReport {
            id: 48,
            cid: 65,
            ordinal,
            tick,
            epoch: 3,
            native_hex: if inherited {
                "a1300008".into()
            } else {
                String::new()
            },
        },
        inherited,
        queued,
    };
    let first = Field {
        epoch: 3,
        start_tick: 100,
        end_tick: 110,
        first: counts(5, 1, 0, 0),
        end: counts(7, 2, 1, 0),
        deliveries: vec![source(6, 103, false, false)],
    };
    let next = Field {
        epoch: 3,
        start_tick: 110,
        end_tick: 120,
        first: first.end,
        end: counts(7, 0, 1, 2),
        deliveries: vec![source(4, 90, true, true), source(5, 102, false, true)],
    };
    let check = |second: &Field| -> anyhow::Result<()> {
        let mut q = Queue::new(&first, Some(&saved))?;
        q.observe(&first)?;
        q.observe(second)
    };
    check(&next).unwrap();
    for i in 0..4 {
        let mut second = next.clone();
        match i {
            0 => second.deliveries[0].report.native_hex = "a1300000".into(),
            1 => second.deliveries[1].report.ordinal = 6,
            2 => second.deliveries[1].report.tick = 115,
            _ => second.deliveries.swap(0, 1),
        }
        assert!(check(&second).is_err());
    }
}
