use super::*;
use crate::bundle::{
    event::EventEnvelope, gc_si_interval::Checker, recording_manifest::ControllerPollWord,
};
use serde_json::{json, Value};

fn row(class: &str, tick: u64, payload: Value) -> EventEnvelope {
    serde_json::from_value(json!({"class":class,"frame":10,"sequence":0,"contract_sha256":"fixture","clock":{"domain":if class.starts_with("dolphin_gc_si"){CLOCK}else{ppc::CLOCK},"tick":tick},"payload":payload})).unwrap()
}
fn pad(seal: bool, p: u64, d: u64, n: u64) -> Value {
    json!({"closing":seal,"ordinal":p+d,"periodic":p,"direct":d,"next_cpu_ordinal":n,"epoch":2})
}
fn block() -> Value {
    let mut b = vec![0; 972];
    b[..4].copy_from_slice(b"EIB1");
    b[4..6].copy_from_slice(&237u16.to_le_bytes());
    b[6..8].copy_from_slice(&1u16.to_le_bytes());
    b[8..16].copy_from_slice(&10u64.to_le_bytes());
    b[16..24].copy_from_slice(&120u64.to_le_bytes());
    b[28..32].copy_from_slice(&0x60000000u32.to_le_bytes());
    json!({"ordinal":10,"epoch":2,"rows":1,"block_hex":hex::encode(b)})
}
fn rows(replay: bool) -> Vec<EventEnvelope> {
    let sample = |index, selector, n| json!({"index":index,"selector":selector,"epoch":2,"next_cpu_ordinal":n,"native_hi":0x80801234u32,"native_lo":0x10203040,"applied_hi":if replay{0x81801234u32}else{0x80801234u32},"applied_lo":0x10203040,"supplied_word":if replay{0x100}else{0},"replayed":replay});
    vec![
        row("frame_boundary", 10, json!({})),
        row(
            FRAME_FENCE,
            100,
            json!({"ordinal":10,"epoch":2,"closing":false}),
        ),
        row(FENCE, 100, pad(false, 4, 2, 10)),
        row(PUBLICATION, 101, sample(6, 0, 10)),
        row(ppc::CPU, 120, block()),
        row(PUBLICATION, 105, sample(7, 1, 11)),
        row(FENCE, 150, pad(true, 5, 3, 11)),
        row(
            FRAME_FENCE,
            150,
            json!({"ordinal":11,"epoch":2,"closing":true}),
        ),
        row("frame_completed", 11, json!({})),
    ]
}
fn check(
    rows: &[EventEnvelope],
    p: Option<&ControllerPollReplay>,
) -> anyhow::Result<super::super::gc_si_interval::Evidence> {
    let mut c = Checker::new(10, 11, false, p);
    for r in rows {
        c.observe(r)?;
    }
    c.finish()
}
#[test]
fn two_native_sources_keep_actual_block_order_and_distinct_clock() {
    let rows = rows(false);
    let proof = check(&rows, None).unwrap();
    assert_eq!(
        proof.interval,
        Interval {
            first: Counts {
                periodic: 4,
                direct: 2
            },
            end: Counts {
                periodic: 5,
                direct: 3
            }
        }
    );
    for (i, k, v) in [
        (3, "index", 7),
        (5, "next_cpu_ordinal", 10),
        (5, "epoch", 3),
        (5, "selector", 0),
        (5, "applied_lo", 4),
        (6, "periodic", 6),
        (6, "next_cpu_ordinal", 10),
        (7, "ordinal", 12),
    ] {
        let mut bad = rows.clone();
        bad[i].payload[k] = json!(v);
        assert!(check(&bad, None).is_err(), "{i}/{k}");
    }
    let mut lost = rows.clone();
    lost.remove(3);
    assert!(check(&lost, None).is_err());
    let mut reordered = rows.clone();
    reordered.swap(4, 5);
    assert!(check(&reordered, None).is_err());
}
#[test]
fn each_publication_consumes_one_source_selected_digital_word_and_preserves_protected_bits() {
    let plan = ControllerPollReplay {
        format: PollReplayFormat::GcSiPad0V1,
        entries: vec![
            ControllerPollWord {
                xid_controls: None,
                selector: 0,
                controller_word: 0x100,
            },
            ControllerPollWord {
                xid_controls: None,
                selector: 1,
                controller_word: 0x100,
            },
        ],
    };
    assert!(plan.valid());
    let mut r = rows(true);
    assert_eq!(check(&r, Some(&plan)).unwrap().coordinates.replayed, 2);
    for key in ["native_lo", "applied_lo", "applied_hi", "supplied_word"] {
        let mut bad = r.clone();
        bad[3].payload[key] = json!(17);
        assert!(check(&bad, Some(&plan)).is_err());
    }
    let mut p = plan.clone();
    p.entries.pop();
    assert!(check(&r, Some(&p)).is_err());
    let mut p = plan.clone();
    p.entries.reverse();
    assert!(check(&r, Some(&p)).is_err());
    let mut p = plan;
    p.entries[0].controller_word = 0x80;
    assert!(!p.valid());
    r[5].payload["replayed"] = json!(false);
    assert!(check(&r, None).is_err());
}

#[test]
fn adjacent_fields_preserve_split_whole_hash_and_reject_empty_seam_counter_relabeling() {
    let one = rows(false);
    let mut two = vec![
        row("frame_boundary", 11, json!({})),
        row(
            FRAME_FENCE,
            150,
            json!({"ordinal":11,"epoch":2,"closing":false}),
        ),
        row(FENCE, 150, pad(false, 5, 3, 11)),
        row(FENCE, 200, pad(true, 5, 3, 11)),
        row(
            FRAME_FENCE,
            200,
            json!({"ordinal":11,"epoch":2,"closing":true}),
        ),
        row("frame_completed", 12, json!({})),
    ];
    for r in &mut two {
        r.frame = 11;
    }
    let mut second = Checker::new(11, 12, false, None);
    for r in &two {
        second.observe(r).unwrap();
    }
    let left = check(&one, None).unwrap();
    let right = second.finish().unwrap();
    assert_eq!(left.interval.end, right.interval.first);
    let mut joined = one.clone();
    joined.remove(7);
    let mut rest = two.clone();
    rest.remove(1);
    joined.extend(rest);
    let read = |rows: &[EventEnvelope]| -> anyhow::Result<_> {
        let mut c = Checker::new(10, 12, false, None);
        for r in rows {
            c.observe(r)?;
        }
        c.finish()
    };
    assert_eq!(
        read(&joined).unwrap().coordinates.fields,
        [left.coordinates.fields, right.coordinates.fields].concat()
    );
    for r in joined
        .iter_mut()
        .filter(|r| r.frame == 11 && r.class == FENCE)
    {
        r.payload["periodic"] = json!(4);
        r.payload["direct"] = json!(4);
    }
    assert!(read(&joined).is_err());
}

#[test]
fn admission_requires_gamecube_both_fences_and_native_interpreter() {
    use crate::bundle::publish_tests::complete_input;
    use crate::event_contracts::EventContractRegistry;
    let mut fixture = complete_input("capture-gcsi", 1, 0);
    let runtime = &mut fixture.runtime;
    runtime.adapter_id = "dolphin-native".into();
    runtime.system = "gamecube".into();
    runtime.content.sha256 = Some("56".repeat(32));
    runtime.firmware_manifest_sha256 = Some("12".repeat(32));
    runtime.runtime_components_sha256 = Some("34".repeat(32));
    runtime.execution_profile = Some(crate::launch::dolphin::gc_pad_recording_profile());
    let req = &mut fixture.validation.request;
    let reg = EventContractRegistry::builtin().unwrap();
    req.event_classes = reg.identities(classes(false)).unwrap();
    assert!(validate_request(runtime, req, RecordingOrigin::NextFrameBoundary).is_ok());
    assert!(validate_request(runtime, req, RecordingOrigin::LaunchFirstInstruction).is_err());
    runtime.system = "wii".into();
    assert!(validate_request(runtime, req, RecordingOrigin::NextFrameBoundary).is_err());
    runtime.system = "gamecube".into();
    runtime.execution_profile = None;
    assert!(validate_request(runtime, req, RecordingOrigin::NextFrameBoundary).is_err());
    req.event_classes.retain(|c| c.id != FENCE);
    assert!(!valid_scope(req, RecordingOrigin::NextFrameBoundary));
}
