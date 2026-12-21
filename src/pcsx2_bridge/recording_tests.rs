use super::*;
#[test]
fn native_word_order_preserves_gpr_halves_cop0_and_fpu_bits() {
    let mut bytes = [0u8; ROW_BYTES];
    for (i, chunk) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        chunk.copy_from_slice(&(i as u64).to_le_bytes());
    }
    bytes[32..40].copy_from_slice(&1u64.to_le_bytes());
    bytes[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
    let (tick, value) = Pcsx2Bridge::<PineSocket>::decode(&bytes, 11, 0).unwrap();
    assert_eq!(tick, 1);
    assert_eq!(value["opcode"], 3);
    assert_eq!(value["delay_slot"], true);
    assert_eq!(value["r0_hi"], u64::MAX);
    assert_eq!(value["r31_hi"], 68);
    assert_eq!(value["cp0_31"], 105);
    assert_eq!(value["fpr31"], 137);
    assert_eq!(value["pcr1"], 144);
    assert_eq!(value["perf1_last_cycle"], 147);
    assert!(Pcsx2Bridge::<PineSocket>::decode(&bytes, 11, 1).is_err());
    bytes[32..40].copy_from_slice(&2u64.to_le_bytes());
    assert!(Pcsx2Bridge::<PineSocket>::decode(&bytes, 11, 0).is_err());
}

#[test]
fn scalar_and_block_contracts_share_one_native_fence() {
    let capability = capability(false).unwrap();
    for id in [PROFILE.opcode, BLOCK_PROFILE.opcode, PROFILE.fence] {
        assert_eq!(
            capability
                .event_classes
                .iter()
                .filter(|e| e.id == id)
                .count(),
            1
        );
    }
    assert_eq!(PROFILE.fence, BLOCK_PROFILE.fence);
    assert_eq!(PROFILE.clock, BLOCK_PROFILE.clock);
}

#[test]
fn saved_window_requires_api13_profile() {
    use crate::live::recording_capability::RecordingCapabilityOrigin::ExternalSaveAlignment;
    for enabled in [false, true] {
        let c = capability(enabled).unwrap();
        assert_eq!(c.origins.contains(&ExternalSaveAlignment), enabled);
        assert_eq!(c.event_classes.iter().any(|x| x.id == SAVED.fence), enabled);
        c.validate(&crate::event_contracts::EventContractRegistry::builtin().unwrap())
            .unwrap();
    }
}

#[test]
fn direct_entry_class_requires_qualified_launch_and_preserves_ordinary_views() {
    use crate::live::recording_capability::RecordingCapabilityOrigin as Origin;
    let base = capability(true).unwrap();
    let entry = capability_with_entry(true, true).unwrap();
    assert!(base
        .event_classes
        .iter()
        .all(|class| class.id != ENTRY.fence));
    assert!(!base.origins.contains(&Origin::LaunchFirstInstruction));
    assert!(entry
        .event_classes
        .iter()
        .any(|class| class.id == ENTRY.fence));
    assert!(entry.origins.contains(&Origin::LaunchFirstInstruction));
    for class in base.event_classes {
        assert!(entry.event_classes.contains(&class));
    }
}

#[test]
fn explicit_iop_profile_preserves_ee_views_and_adds_its_native_fences() {
    let legacy = capability(true).unwrap();
    let iop = capability_for_engines(true, false, false, Some(Secondary::Iop), false).unwrap();
    for name in [IOP.opcode, IOP.fence] {
        assert!(legacy.event_classes.iter().all(|e| e.id != name));
        assert!(iop.event_classes.iter().any(|e| e.id == name && e.exact));
    }
    for class in legacy.event_classes {
        assert!(iop.event_classes.contains(&class));
    }
    assert_eq!(iop.origins, legacy.origins);
    iop.validate(&crate::event_contracts::EventContractRegistry::builtin().unwrap())
        .unwrap();
}
