use super::*;
use serde_json::json;

fn fixture(wii: bool) -> (Boundary, Vec<u8>, Vec<u8>) {
    let mut raw = vec![0; 32];
    raw[24..28].copy_from_slice(&(0xbaadbabeu32 + 192).to_le_bytes());
    raw.extend([0x4d, 0x45, 1, 0, 16, 0, 0, 0]);
    raw.extend(6u64.to_le_bytes());
    raw.extend(*b"EMUCAPPS\x05\0\0\0\x10\0\0\0");
    raw.extend(7u32.to_le_bytes());
    raw.extend([0x60, u8::from(wii), 2, 3, 4, 5, 6]);
    let mut cells = vec![0; 4 * 237];
    cells[4..8].copy_from_slice(&0x60000000u32.to_le_bytes());
    let mut block = b"EIB1".to_vec();
    block.extend(237u16.to_le_bytes());
    block.extend(1u16.to_le_bytes());
    block.extend(0u64.to_le_bytes());
    block.extend(42u64.to_le_bytes());
    block.extend_from_slice(&cells);
    let b = Boundary {
        system: if wii { "wii" } else { "gamecube" }.into(),
        content_sha256: "11".repeat(32),
        firmware_manifest_sha256: "22".repeat(32),
        runtime_components_sha256: "33".repeat(32),
        emulator_build: "44".repeat(32),
        emulator_patchset_sha256: "55".repeat(32),
        state_sha256: hex::encode(Sha256::digest(&raw)),
        saved_frame: 5,
        opening_tick: 40,
        first_tick: 42,
        first_cells_le: hex::encode(cells),
        wii_acl_queue: None,
    };
    (b, raw, block)
}
fn packet(b: &Boundary, raw: &[u8]) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    let marker = serde_json::to_vec(b).unwrap();
    bytes.extend((marker.len() as u32).to_le_bytes());
    bytes.extend(marker);
    bytes.extend(raw);
    bytes
}
#[test]
fn native_state_hardware_and_exact_file_contents_are_bound() {
    for wii in [false, true] {
        let (b, raw, _) = fixture(wii);
        assert_eq!(unpack(&packet(&b, &raw)).unwrap().0, b);
        let mut foreign = b.clone();
        foreign.system = if wii { "gamecube" } else { "wii" }.into();
        assert!(unpack(&packet(&foreign, &raw)).is_err());
        for (index, val) in [(24, 0), (32, 0), (48, 0), (64, 1), (68, 0), (74, 8)] {
            let mut bad = raw.clone();
            bad[index] = val;
            assert!(unpack(&packet(&b, &bad)).is_err());
        }
        let mut appended = raw.clone();
        appended.push(0);
        let mut new_hash = b.clone();
        new_hash.state_sha256 = hex::encode(Sha256::digest(&appended));
        assert!(unpack(&packet(&new_hash, &appended)).is_err());
        let mut pending = packet(&b, &raw);
        pending[..8].copy_from_slice(b"DLPPCP01");
        assert!(unpack(&pending).is_err());
    }
}
#[test]
fn first_actual_eib1_includes_the_final_register_and_tick() {
    let (b, _, data) = fixture(false);
    let check = |raw: &[u8], tick: u64| {
        b.check_dispatch(
            CPU,
            CLOCK,
            tick,
            &json!({"ordinal":0,"epoch":2,"rows":1,"block_hex":hex::encode(raw)}),
        )
    };
    check(&data, 42).unwrap();
    assert!(check(&data, 40).is_err());
    for off in [8, 16, 24, 28, 24 + 32 * 4, data.len() - 1] {
        let mut changed = data.clone();
        changed[off] ^= 1;
        assert!(check(&changed, 42).is_err());
    }
    assert!(b.validate(1).is_err());
}

#[test]
fn saved_window_checks_independent_fences_cells_and_runtime_before_issuing_receipt() {
    use crate::bundle::{
        publish::RecordingStaging,
        publish_tests::complete_input,
        recording_manifest::{EventOrder, RecordingOrigin},
        save_start::{InstructionBoundary, SaveStart},
    };
    use crate::event_contracts::EventContractRegistry;
    let registry = EventContractRegistry::builtin().unwrap();
    for case in [
        "valid",
        "valid_joint",
        "joint_omitted",
        "wrong_hardware",
        "wrong_profile",
        "wrong_sha",
        "wrong_first",
        "bad_end",
        "empty",
        "empty_opening_field",
    ] {
        let (mut b, raw, mut block) = fixture(false);
        b.saved_frame = 10;
        let bytes = packet(&b, &raw);
        let start = SaveStart {
            sha256: hex::encode(Sha256::digest(&bytes)),
            bytes: bytes.len() as u64,
            alignment_frames: 0,
            alignment: InstructionBoundary::DolphinPpc(Box::new(b.clone())),
        };
        let root = tempfile::tempdir().unwrap();
        let name = "capture-saved-dolphin";
        let mut stage = RecordingStaging::prepare(root.path(), name).unwrap();
        stage
            .write_initial_state(&bytes, &start.identity())
            .unwrap();
        let frames = if case == "empty_opening_field" { 2 } else { 1 };
        let mut input = complete_input(name, frames, 0);
        let rt = &mut input.runtime;
        rt.emulator_build = b.emulator_build;
        rt.emulator_patchset_sha256 = b.emulator_patchset_sha256;
        rt.adapter_id = "dolphin-native".into();
        rt.system = if case == "wrong_hardware" {
            "wii"
        } else {
            "gamecube"
        }
        .into();
        rt.content.sha256 = Some(b.content_sha256);
        rt.firmware_manifest_sha256 = Some(b.firmware_manifest_sha256);
        rt.runtime_components_sha256 = Some(b.runtime_components_sha256);
        if case != "wrong_profile" {
            rt.execution_profile = Some(crate::launch::dolphin::instruction_recording_profile());
        }
        input.event_order = Some(EventOrder::GuestEmission);
        input.validation.origin = RecordingOrigin::ExternalSaveAlignment;
        input.validation.request.save_start = Some(start.clone());
        input.validation.request.event_classes = registry
            .identities(["frame_boundary", CPU, FENCE, "frame_completed"])
            .unwrap();
        use crate::bundle::gc_si;
        let joint = case == "valid_joint" || case == "joint_omitted";
        if joint {
            input.runtime.execution_profile =
                Some(crate::launch::dolphin::gc_pad_recording_profile());
            input.validation.request.event_classes =
                registry.identities(gc_si::classes(true)).unwrap();
        }
        let mut w = stage.open_event_writer(100, 1024 * 1024, 4096).unwrap();
        if case == "wrong_first" {
            *block.last_mut().unwrap() ^= 1;
        }
        let fence = |closing, ord| json!({"ordinal":ord,"epoch":2,"closing":closing,"save_sha256":if case=="wrong_sha"{"aa".repeat(32)}else{start.sha256.clone()}});
        let mut rows = vec![
            ("frame_boundary", 10, json!({})),
            (FENCE, 40, fence(false, 0)),
        ];
        let mut frame = 10;
        if case == "empty_opening_field" {
            rows.extend([
                ("frame_completed", 11, json!({})),
                ("frame_boundary", 11, json!({})),
            ]);
        }
        if joint {
            rows.push((gc_si::FENCE,40,json!({"epoch":2,"ordinal":0,"periodic":0,"direct":0,"closing":false,"next_cpu_ordinal":0})));
            if case != "joint_omitted" {
                rows.push((gc_si::PUBLICATION,41,json!({"epoch":2,"index":0,"next_cpu_ordinal":0,"selector":0,"native_hi":0x8080,"native_lo":0x3344,"applied_hi":0x8080,"applied_lo":0x3344,"supplied_word":0,"replayed":false})));
            }
        }
        if case != "empty" {
            rows.push((
                CPU,
                42,
                json!({"ordinal":0,"epoch":2,"rows":1,"block_hex":hex::encode(&block)}),
            ));
        }
        if joint {
            rows.push((gc_si::FENCE,45,json!({"epoch":2,"ordinal":1,"periodic":1,"direct":0,"closing":true,"next_cpu_ordinal":1})));
        }
        rows.extend([
            (
                FENCE,
                45,
                fence(
                    true,
                    match case {
                        "bad_end" => 2,
                        "empty" => 0,
                        _ => 1,
                    },
                ),
            ),
            ("frame_completed", 10 + frames, json!({})),
        ]);
        for (i, (id, tick, p)) in rows.into_iter().enumerate() {
            let c = registry.get(id).unwrap();
            let mut line=serde_json::to_vec(&json!({"sequence":i,"class":id,"contract_sha256":c.contract_sha256,"clock":{"domain":c.clock_domain,"tick":tick},"frame":frame,"payload":p})).unwrap();
            line.push(b'\n');
            w.write_record(&line).unwrap();
            if id == "frame_completed" {
                frame += 1;
            }
        }
        input.validation.terminal.counters.events = w.events();
        input.validation.terminal.counters.bytes = w.bytes();
        w.finish().unwrap();
        let result = stage.publish(&registry, input);
        if case == "valid" || case == "valid_joint" {
            let x = result.unwrap();
            let rec = crate::bundle::instruction_trace::verify(&x.bundle_path, &x.manifest_sha256)
                .unwrap();
            if joint {
                let polls = crate::bundle::snes_controller_polls::verify_for_system(
                    &x.bundle_path,
                    &x.manifest_sha256,
                    None,
                    None,
                )
                .unwrap();
                let facts = serde_json::to_value(&polls).unwrap();
                assert_eq!(facts["polls"], 1);
                assert_eq!(facts["gc_si"]["end"]["periodic"], 1);
            }
            assert_eq!(rec.instruction_records, 1);
            assert_eq!(rec.save_start, Some(start));
        } else {
            assert!(result.is_err(), "{case}");
        }
    }
}

#[test]
fn wii_queue_version_binds_a_span_of_the_decompressed_state() {
    use crate::bundle::wii_acl_queue::SavedQueue;
    let (mut boundary, mut raw, _) = fixture(true);
    let state = [1u8, 7, 7, 7, 7, 7, 7, 7, 0, 0, 0, 0, 9];
    // Two literals, an overlapping six-byte copy, then five final literals.
    let compressed = [0x22, 1, 7, 1, 0, 0x50, 0, 0, 0, 0, 9];
    raw.truncate(64);
    raw[40..48].copy_from_slice(&(state.len() as u64).to_le_bytes());
    raw.extend((compressed.len() as u32).to_le_bytes());
    raw.extend(compressed);
    boundary.state_sha256 = hex::encode(Sha256::digest(&raw));
    boundary.wii_acl_queue = Some(SavedQueue {
        version: 2,
        reports_le: String::new(),
        offset: 8,
        count: 0,
        raw_sha256: hex::encode(Sha256::digest([0; 4])),
        next_source_ordinal: 2,
        tags_le: String::new(),
    });
    let final_packet = |b: &Boundary| {
        let mut result = packet(b, &raw);
        result[..8].copy_from_slice(WII_QUEUE_MAGIC);
        result
    };
    assert!(unpack(&packet(&boundary, &raw)).is_err());
    assert_eq!(unpack(&final_packet(&boundary)).unwrap().0, boundary);
    boundary.wii_acl_queue.as_mut().unwrap().offset = 7;
    assert!(unpack(&final_packet(&boundary)).is_err());
    boundary.wii_acl_queue = None;
    assert!(unpack(&final_packet(&boundary)).is_err());
}
