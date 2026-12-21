use super::*;

fn row(opcode: u16) -> Dispatch {
    Dispatch {
        ordinal: 41,
        tick: 12,
        pc: 0x8c010000,
        opcode,
        slot: 0,
        fetch_sr: 0x70000000,
        sr: 0x70000000,
        ssr: 0x40000000,
        fpscr: 0,
    }
}

#[test]
fn reserved_words_and_unsupported_context_are_rejected() {
    assert!(meaning(row(0xffff)).is_err());
    let mut fadd = row(0xf010);
    assert!(meaning(fadd).is_ok());
    fadd.fpscr = 1 << 19; // Odd numbered source is invalid for FADD DRm,DRn.
    assert!(meaning(fadd).is_err());
    for invalid in [2, 3, 1 << 31] {
        fadd.fpscr = invalid;
        assert!(meaning(fadd).is_err());
    }
}

#[test]
fn rte_fetch_uses_old_sr_and_execution_uses_restored_state() {
    let owner = row(0x002b);
    let m = meaning(owner).unwrap();
    let mut slot = row(9);
    slot.ordinal += 1;
    slot.pc += 2;
    slot.slot = 2;
    slot.sr = owner.ssr;
    check_slot(owner, &m, slot).unwrap();
    assert!(!meaning(slot).unwrap().banked_gpr);
    let mut forged = slot;
    forged.slot = 1;
    assert!(check_slot(owner, &m, forged).is_err());
    forged = slot;
    forged.fetch_sr = slot.sr;
    assert!(check_slot(owner, &m, forged).is_err());
    forged = slot;
    forged.ordinal += 1;
    assert!(check_slot(owner, &m, forged).is_err());
}

#[test]
fn relative_branch_uses_virtual_alias_and_source_endianness() {
    let mut branch = row(0xb04e);
    branch.pc = 0xac010600;
    let m = meaning(branch).unwrap();
    assert_eq!(m.direct_target_pc, Some(0xac0106a0));
    assert_eq!(m.encoded_le, "4eb0");
    assert_eq!(m.return_site_pc, Some(0xac010604));
}
