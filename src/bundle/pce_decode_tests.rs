use super::*;

#[test]
fn flag_branch_uses_observed_status_and_displacement() {
    for (base, mask) in [(0x10, 0x80), (0x50, 0x40), (0x90, 1), (0xd0, 2)] {
        for op in [base, base | 0x20] {
            for p in [0, mask] {
                let taken = (p != 0) == (op & 0x20 != 0);
                let bytes = if taken { vec![op, 0xfe] } else { vec![op] };
                let report =
                    placed(0xffff, p, &bytes, Some(if taken { 0xffff } else { 1 })).unwrap();
                assert_eq!(report["condition_taken"], taken);
                assert_eq!(report["predicate"]["status_mask"], mask);
                if taken {
                    assert_eq!(report["direct_target_pc"], 0xffff);
                    assert!(placed(0xffff, p, &[op], None).is_err());
                } else {
                    assert_eq!(
                        report["decode_status"],
                        "incomplete_unserviced_displacement"
                    );
                    assert_eq!(report["fallthrough_pc"], 1);
                    assert!(placed(0xffff, p, &[op, 0xfe], None).is_err());
                }
            }
        }
    }
}

#[test]
fn indirect_jump_never_treats_data_pointer_as_program_bytes() {
    let jmp = placed(0xe021, 0, &[0x6c, 0x70, 0xe0], Some(0xe080)).unwrap();
    assert!(jmp["direct_target_pc"].is_null());
    assert!(placed(0xe021, 0, &[0x6c, 0x70, 0xe0, 0x80, 0xe0], None).is_err());
    assert_eq!(
        placed(0xe014, 0, &[0x20, 0, 0x41], Some(0x4100)).unwrap()["return_site_pc"],
        0xe017
    );
}
