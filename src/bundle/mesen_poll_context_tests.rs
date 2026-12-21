use super::*;
use crate::bundle::{
    event::ClockPoint,
    instruction_campaign,
    publish::{PublishedRecording, RecordingStaging},
    publish_tests::complete_input,
    snes_controller_polls,
};
use crate::event_contracts::EventContractRegistry;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const JOINT: &str = "snes_controller_poll_with_cpu";
const CPU_FENCE: &str = "snes_instruction_counter_fence";
const POLL_FENCE: &str = "snes_controller_poll_fence";

type Events = Vec<(&'static str, u64, Value)>;

fn publish(
    root: &Path,
    launch: &str,
    contextual: bool,
    edit: impl FnOnce(&mut Events),
) -> Result<PublishedRecording> {
    let mut staging = RecordingStaging::prepare(root, "poll-context")?;
    let registry = EventContractRegistry::builtin()?;
    let mut classes = vec![
        "frame_boundary",
        CPU_FENCE,
        POLL_FENCE,
        JOINT,
        "snes_cpu_dispatch",
        "frame_completed",
    ];
    if contextual {
        classes.push(CLASS);
    }
    let mut events = vec![
        ("frame_boundary", 10, json!({})),
        (
            CPU_FENCE,
            100,
            json!({"ordinal":0,"epoch":1,"closing":false,"native_count":7}),
        ),
        (
            POLL_FENCE,
            100,
            json!({"epoch":1,"native_count":2,"closing":false,"replay_count":1}),
        ),
        (
            CLASS,
            101,
            json!({"epoch":1,"ordinal":3,"main_cpu_boundary_count":7,"debugger_generation":1,"native_word":3,"replay_mask":4095}),
        ),
        (
            JOINT,
            101,
            json!({"epoch":1,"ordinal":3,"native_frame":10,"port":0,"selector":16406,"supplied_word":6,"applied_word":6,"replayed":true,"next_cpu_ordinal":7}),
        ),
        (
            POLL_FENCE,
            105,
            json!({"epoch":1,"native_count":3,"closing":true,"replay_count":1}),
        ),
        (
            CPU_FENCE,
            105,
            json!({"ordinal":0,"epoch":1,"closing":true,"native_count":7}),
        ),
        ("frame_completed", 11, json!({})),
    ];
    edit(&mut events);
    if !contextual {
        events.retain(|(id, _, _)| *id != CLASS);
    }
    let mut writer = staging.open_event_writer(1000, 1024 * 1024, 4096)?;
    let count = events.len() as u64;
    for (sequence, (id, tick, payload)) in events.into_iter().enumerate() {
        let contract = registry.get(id)?;
        let event = EventEnvelope {
            sequence: sequence as u64,
            class: id.into(),
            contract_sha256: contract.contract_sha256.clone(),
            clock: ClockPoint {
                domain: contract.clock_domain.clone(),
                tick,
            },
            frame: 10,
            payload,
        };
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        writer.write_record(&line)?;
    }
    let mut input = complete_input("poll-context", 1, writer.bytes());
    writer.finish()?;
    input.runtime.adapter_id = "mesen2-live".into();
    input.validation.request.event_classes = registry.identities(classes)?;
    input.validation.terminal.counters.events = count;
    input.runtime.launch_id = launch.into();
    Ok(staging.publish(&registry, input)?)
}

fn archive(contextual: bool, edit: impl FnOnce(&mut Events)) -> Result<Value> {
    let root = tempfile::tempdir()?;
    let published = publish(root.path(), "launch-a", contextual, edit)?;
    let receipt =
        snes_controller_polls::verify(&published.bundle_path, &published.manifest_sha256, None)?;
    Ok(serde_json::to_value(receipt)?)
}

#[test]
fn accepted_native_word_changes_interval_hash_but_generation_does_not() {
    let baseline = archive(true, |_| {}).unwrap();
    let raw = archive(true, |e| e[3].2["native_word"] = json!(4)).unwrap();
    let generation = archive(true, |e| e[3].2["debugger_generation"] = json!(3)).unwrap();
    assert_ne!(baseline["latch_stream_sha256"], raw["latch_stream_sha256"]);
    assert_eq!(
        baseline["latch_stream_sha256"],
        generation["latch_stream_sha256"]
    );
    assert_eq!(generation["poll_context"]["debugger_generation"], 3);
    let legacy = archive(false, |_| {}).unwrap();
    assert!(legacy.get("poll_context").is_none());
    assert_ne!(
        legacy["latch_stream_sha256"],
        baseline["latch_stream_sha256"]
    );
}

#[test]
fn sealed_zero_polls_preserve_the_selected_coverage() {
    let empty = |e: &mut Vec<(&str, u64, Value)>| {
        e[2].2["replay_count"] = json!(0);
        e[5].2["native_count"] = json!(2);
        e[5].2["replay_count"] = json!(0);
        e.drain(3..5);
    };
    let contextual = archive(true, empty).unwrap();
    let legacy = archive(false, empty).unwrap();
    assert_eq!(contextual["polls"], 0);
    assert_eq!(
        contextual["poll_context"],
        json!({"debugger_generation":null})
    );
    assert_ne!(
        contextual["latch_stream_sha256"],
        legacy["latch_stream_sha256"]
    );
}

#[test]
fn orphan_missing_or_doubled_context_cannot_verify() {
    for i in 0..3 {
        let err = archive(true, |e| match i {
            0 => {
                e.remove(3);
            }
            1 => {
                e.remove(4);
            }
            _ => {
                e.insert(3, e[3].clone());
            }
        })
        .unwrap_err();
        assert!(err.to_string().contains("context"), "{err:#}");
    }
}

#[test]
fn each_sample_requires_the_native_poll_and_cpu_coordinates() {
    for key in [
        "epoch",
        "ordinal",
        "main_cpu_boundary_count",
        "replay_mask",
        "debugger_generation",
        "native_word",
    ] {
        let error = archive(true, |e| {
            e[3].2[key] = json!(if key == "native_word" { 4096 } else { 0 })
        })
        .unwrap_err();
        assert!(error.to_string().contains("Mesen"), "{key}: {error:#}");
    }
    assert!(archive(true, |e| e[3].1 += 1).is_err());
}

#[test]
fn portable_masks_preserve_native_bits_and_unreplayed_words() {
    for (class, selector, mask) in [
        ("gb_p1_read_with_cpu", 0xff20, 0xf),
        ("gba_keyinput_read_with_cpu", 0x130, 0xff),
        ("gba_keyinput_read_with_cpu", 0x131, 3),
        ("gg_controller_read_with_cpu", 0, 0x80),
        ("gg_controller_read_with_cpu", 0xdc, 0x3f),
        ("sms_controller_read_with_cpu", 0xfe, 0x3f),
    ] {
        let e = EventEnvelope {
            sequence: 1,
            class: class.into(),
            contract_sha256: String::new(),
            clock: ClockPoint {
                domain: "mesen_master_clock".into(),
                tick: 9,
            },
            frame: 0,
            payload: json!({"next_cpu_ordinal":7,"epoch":1,"ordinal":3}),
        };
        let p = Paired {
            frame: 0,
            tick: 9,
            epoch: 1,
            ordinal: 3,
            next_cpu: 7,
            native: 0xff,
            mask,
        };
        assert!(p.validate(&e, selector, 0xff, false).is_ok());
        assert!(p.validate(&e, selector, 0xff ^ mask, true).is_ok());
        assert!(p.validate(&e, selector, 0xff ^ mask, false).is_err());
        if mask < 255 {
            assert!(p.validate(&e, selector, 0, true).is_err());
        }
    }
}

#[test]
fn generation_stays_bound_across_empty_campaign_windows() {
    let mut bound = Some(Coverage::default());
    let observed = |generation| {
        Some(Coverage {
            debugger_generation: Some(generation),
        })
    };
    Coverage::join(&mut bound, observed(4)).unwrap();
    Coverage::join(&mut bound, Some(Coverage::default())).unwrap();
    Coverage::join(&mut bound, observed(4)).unwrap();
    assert!(Coverage::join(&mut bound, observed(5)).is_err());
    assert!(Coverage::join(&mut bound, None).is_err());
    assert!(Coverage::join(&mut None, Some(Coverage::default())).is_err());
}

fn single_window(
    root: &Path,
    launch: &str,
    contextual: bool,
    edit: impl FnOnce(&mut Events),
) -> Result<PathBuf> {
    let path = root.join(launch);
    std::fs::create_dir(&path)?;
    let published = publish(&path, launch, contextual, edit)?;
    let index = path.join("windows.jsonl");
    let scope = json!({"f_start":10,"f_end":11,"origin":"next_frame_boundary"});
    let reference =
        json!({"bundle_path":published.bundle_path,"manifest_sha256":published.manifest_sha256});
    std::fs::write(&index, format!("{scope}\n{reference}\n"))?;
    Ok(index)
}

#[test]
fn campaign_comparison_binds_native_samples_and_allows_independent_debuggers() {
    let root = tempfile::tempdir().unwrap();
    let a = single_window(root.path(), "launch-a", true, |_| {}).unwrap();
    let b = single_window(root.path(), "launch-b", true, |events| {
        events[3].2["debugger_generation"] = json!(2)
    })
    .unwrap();
    let raw = single_window(root.path(), "launch-c", true, |events| {
        events[3].2["native_word"] = json!(2)
    })
    .unwrap();
    let legacy = single_window(root.path(), "launch-d", false, |_| {}).unwrap();
    let compared = instruction_campaign::compare_launches(&a, &b).unwrap();
    assert_eq!(
        compared.first.poll_context.unwrap().debugger_generation,
        Some(1)
    );
    assert_eq!(
        compared.second.poll_context.unwrap().debugger_generation,
        Some(2)
    );
    assert!(instruction_campaign::compare_launches(&a, &raw).is_err());
    assert!(instruction_campaign::compare_launches(&a, &legacy).is_err());
}
