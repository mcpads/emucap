use super::*;

#[test]
fn all_r4300_architectural_banks_use_exact_native_offsets_and_widths() {
    let mut row = [0; STRIDE];
    let u32_at =
        |row: &mut [u8; STRIDE], i: usize, v: u32| row[i..i + 4].copy_from_slice(&v.to_le_bytes());
    let u64_at =
        |row: &mut [u8; STRIDE], i: usize, v: u64| row[i..i + 8].copy_from_slice(&v.to_le_bytes());
    u64_at(&mut row, 0, 100);
    u64_at(&mut row, 8, 555);
    u32_at(&mut row, 16, 0x8000_1234);
    u32_at(&mut row, 20, 0x1234);
    u32_at(&mut row, 24, 0x2401_7000);
    u32_at(&mut row, 28, 1);
    u64_at(&mut row, 288, 0xffff_ffff_1111_2222);
    u64_at(&mut row, 296, u64::MAX);
    for i in 0..32 {
        u64_at(&mut row, 32 + i * 8, i as u64);
        u32_at(&mut row, 304 + i * 4, i as u32);
        u64_at(&mut row, 432 + i * 8, (i as u64) << 32);
    }
    u32_at(&mut row, 304 + 12 * 4, 1 << 26);
    u32_at(&mut row, 688, 500);
    u32_at(&mut row, 692, 501);
    u32_at(&mut row, 696, 1);
    let (tick, payload) = Mupen64PlusHost::decode(&row, 9, 100).unwrap();
    assert_eq!(tick, 555);
    for i in 0..32 {
        assert_eq!(payload[format!("r{i}")], i);
        assert_eq!(
            payload[format!("cp0_{i}")],
            if i == 12 { 1 << 26 } else { i }
        );
        assert_eq!(payload[format!("f{i}")], (i as u64) << 32);
    }
    assert_eq!(payload["physical_address"], 0x1234);
    assert_eq!(payload["delay_slot"], true);
    assert_eq!(payload["hi"], 0xffff_ffff_1111_2222_u64);
    assert_eq!(payload["lo"], u64::MAX);
    assert_eq!(payload["fcr0"], 500);
    assert_eq!(payload["fcr31"], 501);
    assert_eq!(payload["llbit"], true);
    assert!(Mupen64PlusHost::decode(&row, 9, 101).is_err());
    u32_at(&mut row, 304 + 12 * 4, 0);
    assert!(Mupen64PlusHost::decode(&row, 9, 100).is_err());
    for i in 0..32 {
        u64_at(&mut row, 432 + i * 8, u32::MAX.into());
    }
    assert!(Mupen64PlusHost::decode(&row, 9, 100).is_ok());
    u32_at(&mut row, 28, 2);
    assert!(Mupen64PlusHost::decode(&row, 9, 100).is_err());
}

#[test]
fn saved_joybus_replay_requires_native_restore_and_its_port_word_format() {
    use crate::bundle::recording_manifest::{ControllerPollReplay, PollReplayFormat};
    use crate::live::recording_capability::RecordingCapabilityOrigin;
    let new = capability(true, false, false, false).unwrap();
    assert_eq!(new.poll_replay, Some(PollReplayFormat::N64Port0V1));
    assert_eq!(
        new.poll_replay_origins,
        [RecordingCapabilityOrigin::ExternalSaveAlignment]
    );
    assert!(capability(false, false, false, false)
        .unwrap()
        .poll_replay
        .is_none());
    let plan = |format: &str, selector: u16, controller_word: u64| {
        serde_json::from_value::<ControllerPollReplay>(json!({
            "format":format, "entries":[{"selector":selector, "controller_word":controller_word}]
        }))
        .is_ok_and(|p| p.valid())
    };
    assert!(plan("n64_port0_poll_replay_v1", 1, 0xffff3fff));
    assert!(!plan("n64_port0_poll_replay_v1", 1, 0x8000));
    assert!(!plan("n64_port0_poll_replay_v1", 1, 1 << 32));
    assert!(!plan("n64_port0_poll_replay_v1", 0x4016, 1));
    assert!(plan("snes_port0_poll_replay_v1", 0x4016, 0xfff));
    assert!(!plan("snes_port0_poll_replay_v1", 0x4016, 0x1000));
    assert!(!plan("snes_port0_poll_replay_v1", 1, 0xfff));
}

#[test]
fn pi_copy_classes_require_both_native_sampling_and_readback_exports() {
    for enabled in [false, true] {
        let cap = capability(true, enabled, false, false).unwrap();
        for id in [pi_dma::COPY, pi_dma::FENCE] {
            assert_eq!(cap.event_classes.iter().any(|c| c.id == id), enabled);
        }
        assert!(cap
            .event_classes
            .iter()
            .any(|c| c.id == "n64_joybus_response"));
    }
}

#[test]
fn cold_launch_fence_requires_an_explicit_controlled_interpreter() {
    for enabled in [false, true] {
        let cap = capability(true, true, enabled, false).unwrap();
        assert_eq!(cap.origins.contains(&crate::live::recording_capability::RecordingCapabilityOrigin::LaunchFirstInstruction),enabled);
        assert_eq!(
            cap.event_classes
                .iter()
                .any(|c| c.id == LAUNCH_PROFILE.fence),
            enabled
        );
    }
}

#[test]
fn compact_class_requires_all_block_exports() {
    for enabled in [false, true] {
        let cap = capability(true, true, true, enabled).unwrap();
        assert_eq!(
            cap.event_classes
                .iter()
                .any(|c| c.id == BLOCK_PROFILE.opcode),
            enabled
        );
    }
}
