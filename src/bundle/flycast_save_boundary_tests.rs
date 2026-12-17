use super::*;
use serde_json::json;

fn fixture() -> (Boundary, Vec<u8>, Value) {
    let mut raw = b"EMUCAPFC".to_vec();
    raw.extend(2u32.to_le_bytes());
    raw.extend(1u32.to_le_bytes());
    raw.extend(8u64.to_le_bytes());
    raw.extend(854u32.to_le_bytes());
    raw.extend(0x0100_0000u32.to_le_bytes());
    let mut words = [0u32; 72];
    words[0] = 0x8c010012;
    words[1] = 0x456a;
    words[71] = 0xffff_8001;
    let state: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let row = json!({"ordinal":0,"epoch":2,"pc":words[0],"opcode":words[1],"slot_kind":0,
        "fetch_sr":0,"sr":0,"fpscr":0,"pr":0,"gbr":0,"vbr":0,"ssr":0,"spc":0,"sgr":0,"dbr":0,"fpul":0,"mach":0,"macl":0,
        "gpr_le":hex::encode(&state[64..128]),"r_bank_le":hex::encode(&state[128..160]),
        "fr_bits_le":hex::encode(&state[160..224]),"xf_bits_le":hex::encode(&state[224..])});
    let marker = Boundary {
        system: "dreamcast".into(),
        cpu: "sh4".into(),
        source_launch_id: "launch-source".into(),
        source_park: "post_scheduler".into(),
        saved_frame: 10,
        opening_tick: 40,
        first_tick: 42,
        state_sha256: hex::encode(Sha256::digest(&raw)),
        maple_queue_offset: None,
        maple_queue_count: None,
        state_bytes: raw.len() as u64,
        first_cells_le: hex::encode(state),
        content_sha256: "11".repeat(32),
        firmware_manifest_sha256: "22".repeat(32),
        binary_sha256: "33".repeat(32),
        patchset_sha256: "44".repeat(32),
    };
    (marker, raw, row)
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
fn validates_native_continuation_even_when_bad_bytes_are_rehashed() {
    let (b, raw, _) = fixture();
    assert_eq!(unpack(&packet(&b, &raw)).unwrap().0, b);
    for (offset, value) in [(0, 0), (8, 6), (12, 5), (16, 1), (24, 0), (31, 2)] {
        let mut bad = raw.clone();
        bad[offset] = value;
        let mut changed = b.clone();
        changed.state_sha256 = hex::encode(Sha256::digest(&bad));
        assert!(unpack(&packet(&changed, &bad)).is_err());
    }
    let mut pending = packet(&b, &raw);
    pending[..8].copy_from_slice(b"DSHPND01");
    assert!(unpack(&pending).is_err());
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
        "wrong_hardware",
        "wrong_profile",
        "wrong_sha",
        "wrong_first",
        "bad_end",
        "empty",
        "empty_opening_field",
    ] {
        let (b, raw, mut opcode) = fixture();
        let bytes = packet(&b, &raw);
        let start = SaveStart {
            sha256: hex::encode(Sha256::digest(&bytes)),
            bytes: bytes.len() as u64,
            alignment_frames: 0,
            alignment: InstructionBoundary::FlycastSh4(Box::new(b.clone())),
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
        rt.emulator_build = b.binary_sha256;
        rt.emulator_patchset_sha256 = b.patchset_sha256;
        rt.adapter_id = "flycast-native".into();
        rt.system = if case == "wrong_hardware" {
            "wii"
        } else {
            "dreamcast"
        }
        .into();
        rt.content.sha256 = Some(b.content_sha256);
        rt.firmware_manifest_sha256 = Some(b.firmware_manifest_sha256);
        rt.execution_profile =
            (case != "wrong_profile").then(crate::launch::flycast::instruction_recording_profile);
        input.event_order = Some(EventOrder::GuestEmission);
        input.validation.origin = RecordingOrigin::ExternalSaveAlignment;
        input.validation.request.save_start = Some(start.clone());
        input.validation.request.event_classes = registry
            .identities(["frame_boundary", CPU, FENCE, "frame_completed"])
            .unwrap();
        let mut w = stage.open_event_writer(100, 1024 * 1024, 4096).unwrap();
        if case == "wrong_first" {
            opcode["xf_bits_le"] = json!("00".repeat(64));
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
        if case != "empty" {
            rows.push((CPU, 42, opcode));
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
        if case == "valid" {
            let x = result.unwrap();
            let rec = crate::bundle::instruction_trace::verify(&x.bundle_path, &x.manifest_sha256)
                .unwrap();
            assert_eq!(rec.instruction_records, 1);
            assert_eq!(rec.save_start, Some(start));
        } else {
            assert!(result.is_err(), "{case}");
        }
    }
}

#[test]
fn maple_queue_follows_variable_midi_dma_and_pio_sections() {
    let (mut b, mut raw, _) = fixture();
    raw.resize(2_274_700, 0);
    let size = raw.len() as u64;
    raw[16..24].copy_from_slice(&(size - 24).to_le_bytes());
    let mut write =
        |offset: usize, count: u32| raw[offset..offset + 4].copy_from_slice(&count.to_le_bytes());
    write(2_137_906, 7);
    write(2_274_442 + 7, 17);
    write(2_274_454 + 7 + 17, 5);
    let queue = 2_274_523 + 7 + 17 + 10;
    write(queue, 1);
    b.state_bytes = size;
    b.state_sha256 = hex::encode(Sha256::digest(&raw));
    b.maple_queue_offset = Some(queue as u64);
    b.maple_queue_count = Some(1);
    verify_native(&raw, &b).unwrap();
    b.maple_queue_offset = Some(queue as u64 + 4);
    b.maple_queue_count = Some(0);
    assert!(verify_native(&raw, &b).is_err());
    assert!(native_maple_count(&raw[..queue]).is_err());
}
