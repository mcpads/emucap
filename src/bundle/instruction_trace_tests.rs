use std::fs;

use serde_json::{json, Value};

use super::event::{ClockPoint, EventEnvelope};
use super::instruction_trace::{compare_receipt, verify};
use super::publish::{PublishedRecording, RecordingStaging};
use super::publish_tests::complete_input;
use super::recording_manifest::RecordingOrigin;
use crate::event_contracts::EventContractRegistry;

const MD: &str = "md_cpu_instruction";
const FENCE: &str = "md_instruction_fence";

fn opcode(ordinal: u64) -> (&'static str, Value) {
    let mut state = json!({
        "epoch": 7, "ordinal": ordinal, "pc": 0x200, "opcode": 0x60fe,
        "sr": 0x2700, "usp": 0, "ssp": 0xff8000
    });
    for n in 0..8 {
        state[format!("d{n}")] = json!(0);
        state[format!("a{n}")] = json!(0);
    }
    (MD, state)
}

fn fence(ordinal: u64, closing: bool) -> (&'static str, Value) {
    (
        FENCE,
        json!({"epoch": 7, "ordinal": ordinal, "closing": closing}),
    )
}

fn publish(
    rows: &[(&str, Value)],
    origin: RecordingOrigin,
) -> (tempfile::TempDir, PublishedRecording) {
    publish_at(rows, origin, 10, 4, "capture-trace")
}

fn publish_at(
    rows: &[(&str, Value)],
    origin: RecordingOrigin,
    frame: u64,
    start_tick: u64,
    id: &str,
) -> (tempfile::TempDir, PublishedRecording) {
    publish_in_launch(rows, origin, frame, start_tick, id, "launch-01test")
}

fn publish_in_launch(
    rows: &[(&str, Value)],
    origin: RecordingOrigin,
    frame: u64,
    start_tick: u64,
    id: &str,
    launch_id: &str,
) -> (tempfile::TempDir, PublishedRecording) {
    let registry = EventContractRegistry::builtin().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut staging = RecordingStaging::prepare(root.path(), id).unwrap();
    let mut input = complete_input(id, 1, 0);
    input.runtime.launch_id = launch_id.into();
    input.validation.f_start = frame;
    input.validation.f_end = frame + 1;
    input.validation.terminal.final_frame = frame + 1;
    let mesen = rows.iter().any(|(id, _)| id.starts_with("mesen_"));
    let spc = rows.iter().any(|(id, _)| id.starts_with("snes_spc_"));
    let (system, adapter, dispatch, fence) =
        if rows.iter().any(|(id, _)| id.starts_with("pc98_np2kai_")) {
            (
                "pc98",
                "np2kai-libretro",
                "pc98_np2kai_ia32_instruction",
                "pc98_np2kai_ia32_instruction_fence",
            )
        } else if rows
            .iter()
            .any(|(id, _)| *id == "psp_allegrex_launch_fence")
        {
            (
                "psp",
                "ppsspp-rust-ws",
                "psp_allegrex_instruction",
                "psp_allegrex_launch_fence",
            )
        } else if rows.iter().any(|(id, _)| *id == "md_z80_instruction_fence") {
            (
                "md",
                "mednafen",
                "md_z80_instruction",
                "md_z80_instruction_fence",
            )
        } else if rows
            .iter()
            .any(|(id, _)| *id == "ngp_z80_instruction_fence")
        {
            (
                "ngp",
                "mednafen",
                "ngp_z80_instruction",
                "ngp_z80_instruction_fence",
            )
        } else if rows
            .iter()
            .any(|(id, _)| *id == "saturn_slave_instruction_fence")
        {
            (
                "saturn",
                "mednafen",
                "saturn_slave_instruction",
                "saturn_slave_instruction_fence",
            )
        } else if spc {
            (
                "snes",
                "mesen2",
                "snes_spc_dispatch",
                "snes_spc_instruction_counter_fence",
            )
        } else if mesen {
            (
                "gb",
                "mesen2",
                "mesen_cpu_dispatch",
                "mesen_instruction_counter_fence",
            )
        } else {
            ("md", "mednafen", MD, FENCE)
        };
    input.runtime.system = system.into();
    input.runtime.adapter_id = adapter.into();
    input.validation.origin = origin;
    let req = &mut input.validation.request;
    req.limits.max_events = 10_000;
    req.limits.max_bytes = 8 * 1024 * 1024;
    let mut classes = vec!["frame_boundary", dispatch];
    if rows.iter().any(|(class, _)| *class == fence) {
        classes.push(fence);
    }
    req.event_classes = registry.identities(classes).unwrap();
    let mut writer = staging
        .open_event_writer(
            req.limits.max_events,
            req.limits.max_bytes,
            req.limits.max_line_bytes,
        )
        .unwrap();
    for (sequence, (class, payload)) in std::iter::once(("frame_boundary", json!({})))
        .chain(rows.iter().cloned())
        .enumerate()
    {
        let contract = registry.get(class).unwrap();
        let event = EventEnvelope {
            sequence: sequence as u64,
            class: class.into(),
            contract_sha256: contract.contract_sha256.clone(),
            clock: ClockPoint {
                domain: contract.clock_domain.clone(),
                tick: if sequence == 0 {
                    frame
                } else {
                    let dispatch_offset = if system == "psp" {
                        (sequence as u64).saturating_sub(2)
                    } else {
                        sequence as u64 - 1
                    };
                    start_tick + dispatch_offset * 4
                },
            },
            frame,
            payload,
        };
        let mut line = serde_json::to_vec(&event).unwrap();
        line.push(b'\n');
        writer.write_record(&line).unwrap();
    }
    input.validation.terminal.counters.bytes = writer.bytes();
    input.validation.terminal.counters.events = writer.events();
    writer.finish().unwrap();
    let bundle = staging.publish(&registry, input).unwrap();
    (root, bundle)
}

#[test]
fn verifies_native_interval_across_chunk_seam_and_compares_receipt() {
    let mut rows = vec![fence(0, false)];
    rows.extend((0..4097).map(opcode));
    rows.push(fence(4097, true));
    let (root, bundle) = publish(&rows, RecordingOrigin::ResetRelease);
    let receipt = verify(&bundle.bundle_path, &bundle.manifest_sha256).unwrap();
    assert!(receipt.producer_coverage.verified());
    assert_eq!(receipt.instruction_records, 4097);
    assert_eq!(receipt.chunks.len(), 2);
    assert_eq!(
        receipt.chunks[1].previous_chain_sha256.as_ref(),
        Some(&receipt.chunks[0].chain_sha256)
    );
    assert_eq!(receipt.chunks[1].first_record, 4096);
    assert_eq!(receipt.chunks[0].last.pc, receipt.chunks[1].first.pc);
    let path = root.path().join("receipt.json");
    let original = serde_json::to_value(&receipt).unwrap();
    fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    compare_receipt(&receipt, &path).unwrap();
    for (case, mut changed) in [original.clone(), original.clone(), original]
        .into_iter()
        .enumerate()
    {
        let chunks = changed["chunks"].as_array_mut().unwrap();
        match case {
            0 => {
                chunks.swap(0, 1);
            }
            1 => {
                chunks.pop();
            }
            _ => {
                chunks[1]["previous_chain_sha256"] = json!("00".repeat(32));
            }
        }
        fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(compare_receipt(&receipt, &path).is_err());
    }
    assert!(verify(&bundle.bundle_path, &"00".repeat(32)).is_err());
}

#[test]
fn transport_sequence_cannot_cover_a_missing_native_dispatch() {
    for rows in [
        vec![fence(0, false), opcode(0), opcode(2), fence(3, true)],
        vec![fence(0, false), opcode(0), opcode(0), fence(1, true)],
        vec![fence(0, false), opcode(0), fence(2, true)],
        vec![fence(0, false), opcode(0)],
        vec![opcode(0), fence(0, false), fence(1, true)],
        vec![fence(0, false), fence(0, true), opcode(0)],
        vec![fence(1, false), opcode(1), fence(2, true)],
        vec![
            fence(0, false),
            opcode(0),
            (FENCE, json!({"epoch":8,"ordinal":1,"closing":true})),
        ],
    ] {
        let (_root, bundle) = publish(&rows, RecordingOrigin::ResetRelease);
        assert!(
            verify(&bundle.bundle_path, &bundle.manifest_sha256).is_err(),
            "{rows:?}"
        );
    }
}

#[test]
fn empty_native_interval_and_unfenced_stream_have_distinct_coverage() {
    let (_root, empty) = publish(
        &[fence(42, false), fence(42, true)],
        RecordingOrigin::NextFrameBoundary,
    );
    let receipt = verify(&empty.bundle_path, &empty.manifest_sha256).unwrap();
    assert!(receipt.producer_coverage.verified());
    assert_eq!(receipt.instruction_records, 0);
    let (_root, unfenced) = publish(&[opcode(0)], RecordingOrigin::ResetRelease);
    let receipt = verify(&unfenced.bundle_path, &unfenced.manifest_sha256).unwrap();
    assert!(!receipt.producer_coverage.verified());
    assert_eq!(receipt.instruction_records, 1);
}

#[test]
fn campaign_requires_both_declared_ends_and_every_native_seam_including_idle_frames() {
    use super::instruction_campaign;
    use RecordingOrigin::{NextFrameBoundary, ResetRelease};
    let (_a, a) = publish_at(
        &[fence(0, false), opcode(0), fence(1, true)],
        ResetRelease,
        10,
        20,
        "capture-first",
    );
    let (_b, b) = publish_at(
        &[fence(1, false), fence(1, true)],
        NextFrameBoundary,
        11,
        28,
        "capture-idle",
    );
    let (_c, c) = publish_at(
        &[fence(1, false), opcode(1), fence(2, true)],
        NextFrameBoundary,
        12,
        32,
        "capture-last",
    );
    let root = tempfile::tempdir().unwrap();
    let index = root.path().join("index.jsonl");
    let check = |windows: &[&PublishedRecording]| {
        let mut lines = vec![json!({"origin":"reset_release","f_start":10,"f_end":13}).to_string()];
        for bundle in windows {
            lines.push(
                json!({"bundle_path":bundle.bundle_path,"manifest_sha256":bundle.manifest_sha256})
                    .to_string(),
            );
        }
        fs::write(&index, lines.join("\n")).unwrap();
        instruction_campaign::verify(&index)
    };
    assert!(check(&[&a, &c]).is_err());
    let mut acks = Vec::new();
    let gapped = fs::read(&index).unwrap();
    let err = instruction_campaign::compare_streamed(gapped.as_slice(), &mut acks).unwrap_err();
    assert!(err.to_string().contains("seam"), "{err}");
    let emitted: Vec<Value> = serde_json::Deserializer::from_slice(&acks)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0]["manifest_sha256"], a.manifest_sha256);
    let report = check(&[&a, &b, &c]).unwrap();
    assert_eq!(
        (
            report.windows,
            report.instruction_records,
            report.start.tick,
            report.end.tick
        ),
        (3, 2, 20, 40)
    );
    for bad in [
        vec![&b, &c],
        vec![&a, &b],
        vec![&a, &c],
        vec![&a, &b, &b, &c],
        vec![&b, &a, &c],
    ] {
        assert!(check(&bad).is_err());
    }
    for (start_tick, ordinal, epoch) in [(27, 1, 7), (28, 2, 7), (28, 1, 8)] {
        let mut idle = [fence(ordinal, false), fence(ordinal, true)];
        for (_, row) in &mut idle {
            row["epoch"] = json!(epoch);
        }
        let (_root, mismatched) =
            publish_at(&idle, NextFrameBoundary, 11, start_tick, "capture-change");
        assert!(check(&[&a, &mismatched, &c]).is_err());
    }
    // Independently valid bundles, from different launches or different media.
    for (field, value) in [
        ("launch_id", json!("launch-another")),
        ("emulator_build", json!("another-build")),
        ("firmware_manifest_sha256", json!("ab".repeat(32))),
        ("loaded_rom_regions_sha256", json!("cd".repeat(32))),
        (
            "execution_profile",
            json!({"id":"md_test_profile","conditions_sha256":"ac".repeat(32)}),
        ),
        ("runtime_components_sha256", json!("ab".repeat(32))),
        (
            "content",
            json!({"sha256": "23".repeat(32), "sha1": null, "bytes": 4096, "path_hint": null}),
        ),
    ] {
        let (_root, mut replaced) = publish_at(
            &[fence(1, false), fence(1, true)],
            NextFrameBoundary,
            11,
            28,
            "capture-other",
        );
        let manifest = replaced.bundle_path.join("manifest.json");
        let mut m: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        m["runtime"][field] = value;
        let bytes = serde_json::to_vec(&m).unwrap();
        fs::write(manifest, &bytes).unwrap();
        use sha2::{Digest, Sha256};
        replaced.manifest_sha256 = hex::encode(Sha256::digest(bytes));
        assert!(check(&[&a, &replaced, &c])
            .unwrap_err()
            .to_string()
            .contains("changed between windows"));
    }
}

#[test]
fn independent_campaign_comparison_checks_each_register_and_allows_a_new_epoch() {
    use super::instruction_campaign::compare_launches;
    let index = |launch: &str, d0: u32, epoch: u64, firmware: Option<&str>| {
        let mut rows = [fence(0, false), opcode(0), fence(1, true)];
        rows[1].1["d0"] = json!(d0);
        for (_, payload) in &mut rows {
            payload["epoch"] = json!(epoch);
        }
        let (root, bundle) = publish_in_launch(
            &rows,
            RecordingOrigin::ResetRelease,
            10,
            20,
            "capture-compare",
            launch,
        );
        let mut bundle = bundle;
        if let Some(digest) = firmware {
            use sha2::{Digest, Sha256};
            let path = bundle.bundle_path.join("manifest.json");
            let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            manifest["runtime"]["firmware_manifest_sha256"] = json!(digest);
            let bytes = serde_json::to_vec(&manifest).unwrap();
            fs::write(path, &bytes).unwrap();
            bundle.manifest_sha256 = hex::encode(Sha256::digest(bytes));
        }
        let index = root.path().join("index.jsonl");
        let scope = json!({"origin":"reset_release","f_start":10,"f_end":11});
        let window =
            json!({"bundle_path":bundle.bundle_path,"manifest_sha256":bundle.manifest_sha256});
        fs::write(&index, format!("{scope}\n{window}\n")).unwrap();
        (root, index)
    };
    let (_a, a) = index("launch-first", 2, 7, Some(&"33".repeat(32)));
    let (_b, b) = index("launch-second", 2, 9, Some(&"33".repeat(32)));
    let (_c, c) = index("launch-third", 3, 9, Some(&"33".repeat(32)));
    let (_d, d) = index("launch-fourth", 2, 9, Some(&"44".repeat(32)));
    assert!(compare_launches(&a, &d)
        .unwrap_err()
        .to_string()
        .contains("execution build or content differs"));
    assert!(compare_launches(&a, &a)
        .unwrap_err()
        .to_string()
        .contains("distinct launches"));
    assert_eq!(
        compare_launches(&a, &b).unwrap().first.instruction_records,
        1
    );
    let contents = |path| fs::read_to_string(path).unwrap();
    let both = contents(&a) + &contents(&b);
    let mut acks = Vec::new();
    let streamed =
        super::instruction_campaign::compare_streamed(both.as_bytes(), &mut acks).unwrap();
    assert_eq!(
        serde_json::to_value(streamed).unwrap(),
        serde_json::to_value(compare_launches(&a, &b).unwrap()).unwrap()
    );
    let emitted: Vec<Value> = serde_json::Deserializer::from_slice(&acks)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(emitted.len(), 2);
    assert_eq!(emitted[0]["campaign"], 1);
    assert_eq!(emitted[1]["campaign"], 2);
    for (text, message) in [
        (contents(&a), "empty campaign index"),
        (both + "extra\n", "unexpected rows"),
        (contents(&a) + &contents(&a), "distinct launches"),
        (
            contents(&a) + &contents(&c),
            "guest dispatch stream differs",
        ),
    ] {
        let error =
            super::instruction_campaign::compare_streamed(text.as_bytes(), Vec::new()).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    assert!(compare_launches(&a, &c)
        .unwrap_err()
        .to_string()
        .contains("guest dispatch stream differs"));
}

#[test]
fn mesen_local_ordinals_must_match_the_absolute_counter_span() {
    for fence in [
        "mesen_instruction_counter_fence",
        "snes_spc_instruction_counter_fence",
    ] {
        for (opening, closing, native_end, valid) in
            [(0, 0, 41, true), (0, 0, 42, false), (1, 1, 41, false)]
        {
            let rows = [
                (
                    fence,
                    json!({"epoch":7,"ordinal":opening,"native_count":41,"closing":false}),
                ),
                (
                    fence,
                    json!({"epoch":7,"ordinal":closing,"native_count":native_end,"closing":true}),
                ),
            ];
            let (_root, bundle) = publish_at(
                &rows,
                RecordingOrigin::NextFrameBoundary,
                11,
                28,
                "capture-idle",
            );
            assert_eq!(
                verify(&bundle.bundle_path, &bundle.manifest_sha256).is_ok(),
                valid
            );
        }
    }
}

#[test]
fn np2kai_sparse_encoding_requires_observed_mask_and_segment_coordinates() {
    const OP: &str = "pc98_np2kai_ia32_instruction";
    const END: &str = "pc98_np2kai_ia32_instruction_fence";
    let registry = EventContractRegistry::builtin().unwrap();
    let mut state = json!({});
    for field in &registry.get(OP).unwrap().payload_fields {
        state[&field.path] = json!(field.min.unwrap_or(0));
    }
    state["byte_count"] = json!(2);
    state["exception_vector"] = json!(u32::MAX);
    state["instruction_bytes"] = json!("7500");
    state["cs_base"] = json!(0xffff0000u32);
    state["eip"] = json!(0x10020);
    state["pc"] = json!(0x20);
    let check = |payload| {
        let (_temp, bundle) = publish(
            &[
                (END, json!({"ordinal":0,"epoch":0,"closing":false})),
                (OP, payload),
                (END, json!({"ordinal":1,"epoch":0,"closing":true})),
            ],
            RecordingOrigin::NextFrameBoundary,
        );
        verify(&bundle.bundle_path, &bundle.manifest_sha256)
    };
    assert_eq!(check(state.clone()).unwrap().instruction_records, 1);
    for (key, value) in [
        ("instruction_bytes", json!("75ff")),
        ("instruction_bytes", json!("75")),
        ("fetched_mask", json!(4)),
        ("exception_vector", json!(1)),
        ("outcome", json!(1)),
        ("pc", json!(0xffff0020u32)),
        ("operand_width", json!(24)),
    ] {
        let mut bad = state.clone();
        bad[key] = value;
        assert!(check(bad).is_err(), "{key}");
    }
}

#[test]
fn allegrex_cold_origin_requires_actual_first_dispatch_at_the_parked_boot_pc() {
    const FENCE: &str = "psp_allegrex_launch_fence";
    let opening = json!({"entry_pc":0x8800000, "ordinal":0, "epoch":1, "closing":false, "initial_partial_frame":true});
    let closing = json!({"entry_pc":0x8800000, "ordinal":1, "epoch":1, "closing":true, "initial_partial_frame":false});
    let first = json!({"ordinal":0,"epoch":1,"pc":0x8800000,"opcode":0,"next_pc":0,"delay_slot":false,"hi":0,"lo":0,"llbit":false,"fcr0":0,"fcr31":0,"fpcond":false,"gpr_le":"00".repeat(128),"fpr_bits_le":"00".repeat(128),"vfpu_bits_le":"00".repeat(512),"vfpu_ctrl_le":"00".repeat(64)});
    for (field, value, tick, valid) in [
        ("entry_pc", json!(0x8800000), 0, true),
        ("entry_pc", json!(0x8800004), 0, false),
        ("initial_partial_frame", json!(false), 0, false),
        ("ordinal", json!(1), 0, false),
        ("entry_pc", json!(0x8800000), 4, false),
    ] {
        let mut open = opening.clone();
        open[field] = value;
        let (_root, bundle) = publish_at(
            &[
                (FENCE, open),
                ("psp_allegrex_instruction", first.clone()),
                (FENCE, closing.clone()),
            ],
            RecordingOrigin::LaunchFirstInstruction,
            0,
            tick,
            "capture-cold-psp",
        );
        assert_eq!(
            verify(&bundle.bundle_path, &bundle.manifest_sha256).is_ok(),
            valid
        );
    }
}

#[test]
fn md_z80_fences_preserve_held_reset_and_monotone_halt_refresh_counts() {
    let fence = |closing, refresh| {
        (
            "md_z80_instruction_fence",
            json!({
                "ordinal":0,"epoch":2,"closing":closing,"halt_refreshes":refresh,"irq_entries":0,
                "reset_asserted":true,"bus_requested":false,"halted":false,
            }),
        )
    };
    for (origin, open, close, accept) in [
        (RecordingOrigin::ResetRelease, 0, 0, true),
        (RecordingOrigin::ResetRelease, 1, 1, false),
        (RecordingOrigin::NextFrameBoundary, 5, 4, false),
    ] {
        let (_folder, bundle) = publish_at(
            &[fence(false, open), fence(true, close)],
            origin,
            0,
            0,
            "capture-z80",
        );
        assert_eq!(
            verify(&bundle.bundle_path, &bundle.manifest_sha256).is_ok(),
            accept
        );
    }
}

#[test]
fn ngp_sound_fences_require_disabled_reset_and_monotone_nmi_and_reset_counts() {
    let fence = |closing, enabled, nmi, resets| {
        (
            "ngp_z80_instruction_fence",
            json!({"closing":closing,"enabled":enabled,"halted":false,"ordinal":0,"epoch":2,
               "halt_refreshes":0,"irq_entries":0,"nmi_entries":nmi,"chip_resets":resets}),
        )
    };
    for (origin, open, close, accepted) in [
        (
            RecordingOrigin::ResetRelease,
            fence(false, false, 1, 1),
            fence(true, true, 1, 2),
            true,
        ),
        (
            RecordingOrigin::ResetRelease,
            fence(false, true, 1, 1),
            fence(true, true, 0, 0),
            false,
        ),
        (
            RecordingOrigin::NextFrameBoundary,
            fence(false, true, 2, 1),
            fence(true, false, 1, 1),
            false,
        ),
        (
            RecordingOrigin::NextFrameBoundary,
            fence(false, true, 1, 2),
            fence(true, false, 1, 1),
            false,
        ),
    ] {
        let (_dir, bundle) = publish_at(&[open, close], origin, 0, 17, "capture-sound-z80");
        assert_eq!(
            verify(&bundle.bundle_path, &bundle.manifest_sha256).is_ok(),
            accepted
        );
    }
}

#[test]
fn saturn_slave_requires_physical_enable_transitions_and_an_idle_disabled_clock() {
    let fence = |closing, enabled, enables, disables| {
        (
            "saturn_slave_instruction_fence",
            json!({"closing":closing,"enabled":enabled,"enables":enables,"disables":disables,"ordinal":0,"epoch":3}),
        )
    };
    let run = |a, b| {
        let (_root, bundle) = publish_at(
            &[a, b],
            RecordingOrigin::NextFrameBoundary,
            5,
            8,
            "capture-saturn",
        );
        verify(&bundle.bundle_path, &bundle.manifest_sha256).is_ok()
    };
    assert!(run(fence(false, false, 2, 2), fence(true, true, 3, 2)));
    assert!(!run(fence(false, false, 2, 2), fence(true, true, 2, 2)));
    assert!(!run(fence(false, true, 3, 2), fence(true, false, 2, 2)));
    // Test fixture advances the clock by four ticks between the disabled fences.
    assert!(!run(fence(false, false, 2, 2), fence(true, false, 2, 2)));
}
