use super::*;
use crate::bundle::event::ClockPoint;
use serde_json::{json, Value};

fn event(tick: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
        sequence: 0,
        class: "nds_scheduler_instruction".into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            domain: "desmume.dispatch_order".into(),
            tick,
        },
        frame: 1,
        payload,
    }
}

fn opening() -> ObservedScheduler {
    let mut observed = ObservedScheduler::default();
    let open = event(
        20,
        json!({"ordinal":20,"closing":false,"arm9_ordinal":12,"arm9_tick":100,
        "arm7_ordinal":8,"arm7_tick":100}),
    );
    observed.observe("arm9+arm7", &open, true).unwrap();
    observed
}

fn row(global: u64, cpu: u64, local: u64, tick: u64) -> EventEnvelope {
    event(
        global,
        json!({"ordinal":global,"cpu_id":cpu,"local_ordinal":local,"cpu_tick":tick,
        "cpsr":0x1f,"width":4,"opcode":0xe1a00000u32,"spsr_valid":false,"spsr":0}),
    )
}

#[test]
fn joint_scheduler_preserves_each_cpu_clock_and_count() {
    let mut observed = opening();
    observed
        .observe("arm9+arm7", &row(20, 0, 12, 110), false)
        .unwrap();
    observed
        .observe("arm9+arm7", &row(21, 1, 8, 103), false)
        .unwrap();
    let close = event(
        22,
        json!({"ordinal":22,"closing":true,"arm9_ordinal":13,"arm9_tick":120,
        "arm7_ordinal":9,"arm7_tick":120}),
    );
    observed.observe("arm9+arm7", &close, true).unwrap();
    assert_eq!(observed.interval().unwrap().end.arm7.unwrap().ordinal, 9);
}

#[test]
fn joint_rejects_missing_cpu_dispatch_and_hidden_clock_regression() {
    assert!(opening()
        .observe("arm9+arm7", &row(21, 0, 12, 100), false)
        .is_err());
    assert!(opening()
        .observe("arm9+arm7", &row(20, 1, 9, 100), false)
        .is_err());
    let mut observed = opening();
    observed
        .observe("arm9+arm7", &row(20, 0, 12, 110), false)
        .unwrap();
    assert!(observed
        .observe("arm9+arm7", &row(21, 0, 13, 109), false)
        .is_err());
    let mut idle = opening();
    let bad = event(
        20,
        json!({"ordinal":20,"closing":true,"arm9_ordinal":12,"arm9_tick":120,
        "arm7_ordinal":8,"arm7_tick":99}),
    );
    assert!(idle.observe("arm9+arm7", &bad, true).is_err());
}

#[test]
fn idle_selected_cpu_allows_other_cpu_dispatches_and_preserves_tick_span() {
    let mut observed = ObservedScheduler::default();
    observed
        .observe(
            "arm7",
            &event(
                101,
                json!({"ordinal":8,"closing":false,"global_ordinal":20}),
            ),
            true,
        )
        .unwrap();
    observed
        .observe(
            "arm7",
            &event(120, json!({"ordinal":8,"closing":true,"global_ordinal":32})),
            true,
        )
        .unwrap();
    let window = observed.interval().unwrap();
    assert_eq!(window.end.global_ordinal - window.start.global_ordinal, 12);
    assert_eq!(
        window.end.arm7.unwrap().tick - window.start.arm7.unwrap().tick,
        19
    );
    assert_eq!(window.start.arm9, None);
}

#[test]
fn rejects_thumb_width_and_spsr_validity_mismatches() {
    let mut bad = row(20, 0, 12, 100);
    bad.payload["cpsr"] = json!(0x3f);
    assert!(opening().observe("arm9+arm7", &bad, false).is_err());
    bad.payload["cpsr"] = json!(0x12);
    assert!(opening().observe("arm9+arm7", &bad, false).is_err());
}

#[test]
fn opening_fence_binds_absolute_scheduler_counter_to_both_cpu_counters() {
    let mut observed = ObservedScheduler::default();
    let bad = event(
        20,
        json!({"ordinal":20, "arm9_ordinal":13,"arm9_tick":100,
        "arm7_ordinal":8,"arm7_tick":100,"closing":false}),
    );
    assert!(observed.observe("arm9+arm7", &bad, true).is_err());
    let single = event(
        100,
        json!({"ordinal":21,"global_ordinal":20,"closing":false}),
    );
    assert!(observed.observe("arm7", &single, true).is_err());
}

fn launch_fence(counts: [u64; 2], closing: bool) -> EventEnvelope {
    let global = counts[0] + counts[1];
    let mut e = event(
        global,
        json!({
            "epoch":7, "ordinal":global, "arm9_ordinal":counts[0],"arm9_tick":100,"arm7_ordinal":counts[1],"arm7_tick":100,
            "arm9_entry_pc":0x02000400,"arm9_entry_opcode":0xe3a00102u32,"arm9_entry_width":4,
            "arm7_entry_pc":0x03800002,"arm7_entry_opcode":0x2307,"arm7_entry_width":2,
            "closing":closing
        }),
    );
    e.class = LAUNCH.into();
    e.frame = 0;
    e
}
fn entry_dispatch(global: u64, cpu: usize) -> EventEnvelope {
    let mut e = row(global, cpu as u64, 0, 100);
    e.frame = 0;
    let (pc, op, width, cpsr) = if cpu == 0 {
        (0x02000400, 0xe3a00102u32, 4, 0x1f)
    } else {
        (0x03800002, 0x2307, 2, 0x3f)
    };
    for (k, v) in [("pc", pc), ("opcode", op), ("width", width), ("cpsr", cpsr)] {
        e.payload[k] = json!(v);
    }
    e
}
fn at_launch() -> ObservedScheduler {
    let mut s = ObservedScheduler::default();
    s.observe("arm9+arm7", &launch_fence([0, 0], false), true)
        .unwrap();
    s
}
#[test]
fn direct_entry_requires_the_first_actual_dispatch_of_both_cpus_in_either_order() {
    for first in 0..2 {
        let mut s = at_launch();
        s.observe("arm9+arm7", &entry_dispatch(0, first), false)
            .unwrap();
        let mut one = [0; 2];
        one[first] = 1;
        assert!(s
            .observe("arm9+arm7", &launch_fence(one, true), true)
            .is_err());
        s.observe("arm9+arm7", &entry_dispatch(1, 1 - first), false)
            .unwrap();
        s.observe("arm9+arm7", &launch_fence([1, 1], true), true)
            .unwrap();
        let entry = s.interval().unwrap().direct_entry.unwrap();
        assert_eq!(
            (entry.arm9.pc, entry.arm9.opcode, entry.arm9.width),
            (0x02000400, 0xe3a00102, 4)
        );
        assert_eq!(
            (entry.arm7.pc, entry.arm7.opcode, entry.arm7.width),
            (0x03800002, 0x2307, 2)
        );
    }
}
#[test]
fn rejects_each_lanes_wrong_opcode_address_width_or_late_start() {
    for cpu in 0..2 {
        for k in ["pc", "opcode", "width"] {
            let mut bad = entry_dispatch(0, cpu);
            let n = bad.payload[k].as_u64().unwrap();
            bad.payload[k] = json!(n ^ if k == "width" { 6 } else { 4 });
            assert!(
                at_launch().observe("arm9+arm7", &bad, false).is_err(),
                "{cpu} {k}"
            );
        }
        let mut counts = [0; 2];
        counts[cpu] = 1;
        assert!(ObservedScheduler::default()
            .observe("arm9+arm7", &launch_fence(counts, false), true)
            .is_err());
    }
    assert!(at_launch()
        .observe("arm9+arm7", &launch_fence([0, 0], true), true)
        .is_err());
}
#[test]
fn rejects_replaced_fence_and_changed_entry_declarations_at_the_end() {
    let mut s = at_launch();
    for cpu in 0..2 {
        s.observe("arm9+arm7", &entry_dispatch(cpu as u64, cpu), false)
            .unwrap();
    }
    for cpu in ["arm9", "arm7"] {
        for field in ["pc", "opcode", "width"] {
            let mut bad = launch_fence([1, 1], true);
            let k = format!("{cpu}_entry_{field}");
            let n = bad.payload[&k].as_u64().unwrap();
            bad.payload[&k] = json!(n ^ if field == "width" { 6 } else { 4 });
            assert!(s.observe("arm9+arm7", &bad, true).is_err(), "{k}");
        }
    }
    let mut wrong = launch_fence([1, 1], true);
    wrong.class = "nds_scheduler_instruction_fence".into();
    assert!(s.observe("arm9+arm7", &wrong, true).is_err());
}

#[test]
fn campaign_preserves_joint_entry_across_ordinary_vblank_continuation() {
    use crate::bundle::{
        instruction_campaign, publish::RecordingStaging, publish_tests::complete_input,
    };
    use crate::event_contracts::EventContractRegistry;
    let registry = EventContractRegistry::builtin().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut index =
        String::from("{\"origin\":\"launch_first_instruction\",\"f_start\":0,\"f_end\":2}\n");
    for frame in 0..2 {
        let id = format!("capture-nds-{frame}");
        let launch = frame == 0;
        let fence = if launch {
            LAUNCH
        } else {
            "nds_scheduler_instruction_fence"
        };
        let mut input = complete_input(&id, 1, 0);
        input.runtime.system = "nds".into();
        input.runtime.adapter_id = "desmume-nds-rust-gdb".into();
        input.validation.origin = if launch {
            RecordingOrigin::LaunchFirstInstruction
        } else {
            RecordingOrigin::NextFrameBoundary
        };
        input.validation.f_start = frame;
        input.validation.f_end = frame + 1;
        input.validation.terminal.final_frame = frame + 1;
        input.validation.request.event_classes = registry
            .identities(["frame_boundary", JOINT, fence, "frame_completed"])
            .unwrap();
        let mut stage = RecordingStaging::prepare(root.path(), &id).unwrap();
        let mut writer = stage.open_event_writer(1000, 1024 * 1024, 4096).unwrap();
        let mut sequence = 0;
        let mut append = |class: &str, tick: u64, mut payload: Value| {
            let schema = registry.get(class).unwrap();
            for field in &schema.payload_fields {
                if payload.get(&field.path).is_none() {
                    payload[&field.path] = json!(0);
                }
            }
            let envelope = EventEnvelope {
                sequence,
                class: class.into(),
                frame,
                contract_sha256: schema.contract_sha256.clone(),
                clock: ClockPoint {
                    domain: schema.clock_domain.clone(),
                    tick,
                },
                payload,
            };
            let mut line = serde_json::to_vec(&envelope).unwrap();
            line.push(b'\n');
            writer.write_record(&line).unwrap();
            sequence += 1;
        };
        append("frame_boundary", frame, json!({}));
        for closing in [false, true] {
            let local = frame + u64::from(closing);
            let mut p = launch_fence([local, local], closing).payload;
            if !launch {
                p.as_object_mut()
                    .unwrap()
                    .retain(|key, _| !key.contains("_entry_"));
            }
            p["epoch"] = json!(7);
            append(fence, local * 2, p);
            if !closing {
                for cpu in 0..2 {
                    let global = frame * 2 + cpu as u64;
                    let mut p = entry_dispatch(global, cpu).payload;
                    p["epoch"] = json!(7);
                    p["local_ordinal"] = json!(frame);
                    append(JOINT, global, p);
                }
            }
        }
        append("frame_completed", frame + 1, json!({}));
        input.validation.terminal.counters.bytes = writer.bytes();
        input.validation.terminal.counters.events = writer.events();
        writer.finish().unwrap();
        let published = stage.publish(&registry, input).unwrap();
        if launch {
            let checked = crate::bundle::publish::verify_published_recording(
                &published.bundle_path,
                &registry,
            )
            .unwrap();
            let manifest = checked.manifest;
            for spoof in [
                vec![
                    "frame_boundary",
                    JOINT,
                    "nds_scheduler_instruction_fence",
                    "frame_completed",
                ],
                vec![
                    "frame_boundary",
                    "nds_arm7_instruction",
                    LAUNCH,
                    "frame_completed",
                ],
                vec![
                    "frame_boundary",
                    JOINT,
                    LAUNCH,
                    "nds_scheduler_instruction_fence",
                    "frame_completed",
                ],
                vec!["frame_boundary", JOINT, LAUNCH],
            ] {
                let mut bad = manifest.clone();
                bad.request.event_classes = registry.identities(spoof).unwrap();
                assert!(crate::bundle::instruction_trace::selected_profile(&bad).is_err());
            }
            let mut bad = manifest.clone();
            bad.scope.f_start = 1;
            bad.scope.f_end = 2;
            assert!(crate::bundle::instruction_trace::selected_profile(&bad).is_err());
            let mut bad = manifest;
            bad.scope.origin = RecordingOrigin::NextFrameBoundary;
            assert!(crate::bundle::instruction_trace::selected_profile(&bad).is_err());
        }
        index+=&json!({"bundle_path":published.bundle_path,"manifest_sha256":published.manifest_sha256}).to_string();
        index.push('\n');
    }
    let path = root.path().join("campaign.jsonl");
    std::fs::write(&path, index).unwrap();
    let campaign = instruction_campaign::verify(&path).unwrap();
    let scheduler = campaign.scheduler.unwrap();
    assert_eq!(scheduler.direct_entry.unwrap().arm7.width, 2);
    assert_eq!(scheduler.end.global_ordinal, 4);
    assert_eq!((campaign.windows, campaign.instruction_records), (2, 4));
}
