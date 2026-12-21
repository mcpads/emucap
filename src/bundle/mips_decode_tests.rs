use super::*;

#[test]
fn linked_targets_and_delay_slots_use_the_dispatch_address_space() {
    let pc = 0x8000_1000;
    let jal = 0x0c00_0800;
    let p = psx(pc, jal, "matches_exe_text").unwrap();
    assert_eq!(p.instruction_bytes, [0, 8, 0, 12]);
    assert_eq!(p.static_control.direct_target_pc, Some(0x8000_2000));
    assert_eq!(p.static_control.return_site_pc, Some(0x8000_1008));
    let n = n64(pc, jal, 0, "matches_cartridge").unwrap();
    assert_eq!(n.instruction_bytes, [12, 0, 8, 0]);
    assert_eq!(
        n.static_control.direct_target_pc,
        Some(0xffff_ffff_8000_2000)
    );
    assert_eq!(n.static_control.delay_slot_pc, Some(0xffff_ffff_8000_1004));
    assert_eq!(n.static_control.delay_slot_execution, Some("always"));
}

#[test]
fn double_precision_odd_register_uses_recorded_fr_mode() {
    let ldc1_f1 = 0xd401_0000;
    assert!(n64(0, ldc1_f1, 0, "outside_cartridge").is_err());
    let n = n64(0, ldc1_f1, 1 << 26, "outside_cartridge").unwrap();
    assert_eq!(n.profile, vr4300::FR1_PROFILE_ID);
}
