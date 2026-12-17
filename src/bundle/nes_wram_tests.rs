use super::*;

fn row(l: &Ledger, kind: u8, address: u16, value: u8, pc: u16, opcode: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&l.order().unwrap().to_le_bytes());
    bytes[8..16].copy_from_slice(&l.cpu.to_le_bytes());
    bytes[16..24].copy_from_slice(&(l.tick + 1).to_le_bytes());
    bytes[24..26].copy_from_slice(&address.to_le_bytes());
    bytes[26..28].copy_from_slice(&pc.to_le_bytes());
    bytes[28..31].copy_from_slice(&[kind, value, opcode]);
    bytes
}

fn fetch(l: &mut Ledger, pc: u16, opcode: u8) {
    let bytes = row(l, 0, pc, opcode, pc, opcode);
    l.row(&bytes, 0x200).unwrap();
}

fn store(l: &mut Ledger, pc: u16, address: u16) {
    fetch(l, pc, 0x8d);
    let bytes = row(l, 1, address, 0xe8, pc, 0x8d);
    l.row(&bytes, 0x200).unwrap();
}

#[test]
fn the_last_same_value_store_owns_all_four_mirrors() {
    let mut l = Ledger::default();
    fetch(&mut l, 0x200, 0xe8);
    store(&mut l, 0x8009, 0x0200);
    fetch(&mut l, 0x1200, 0xe8);
    store(&mut l, 0x8016, 0x0a00);
    fetch(&mut l, 0x1a00, 0xe8);
    assert_eq!((l.unknown, l.known, l.selected_writes), (1, 2, 2));
    assert!(l.matches[0]["last_write"].is_null());
    assert_eq!(l.matches[1]["last_write"]["dispatch"]["pc"], 0x8009);
    assert_eq!(l.matches[2]["last_write"]["dispatch"]["pc"], 0x8016);
    assert_eq!(l.matches[2]["last_write"]["address"], 0xa00);
    assert_eq!(l.matches[2]["fetch"]["pc"], 0x1a00);
    assert!(check(0x1fff).is_ok());
    assert!(check(0x2000).is_err());
}

#[test]
fn a_store_crossing_the_left_boundary_does_not_invent_a_dispatch() {
    let mut l = Ledger {
        cpu: 21,
        ..Ledger::default()
    };
    l.row(&row(&l, 1, 0x200, 0xe8, 0x8000, 0x8d), 0x200)
        .unwrap();
    fetch(&mut l, 0xa00, 0xe8);
    assert!(l.matches[0]["last_write"]["dispatch"].is_null());
    l.row(&row(&l, 2, 0x200, 0xca, 0, 0), 0x200).unwrap();
    fetch(&mut l, 0x1200, 0xca);
    assert_eq!(l.matches[1]["last_write"]["actor"], "cpu_other");
    assert!(l.matches[1]["last_write"]["dispatch"].is_null());
}

#[test]
fn reject_misattribution_out_of_order_rows_and_changed_bytes_outside_the_query() {
    for field in [0, 8, 26, 28, 30, 31] {
        let mut l = Ledger::default();
        fetch(&mut l, 0x8000, 0x8d);
        let mut bad = row(&l, 1, 0x200, 0xca, 0x8000, 0x8d);
        bad[field] ^= 1;
        assert!(l.row(&bad, 0x200).is_err(), "field {field}");
    }
    let mut l = Ledger::default();
    store(&mut l, 0x8000, 0x0201);
    assert!(l
        .row(&row(&l, 0, 0x1a01, 0xca, 0x1a01, 0xca), 0x200)
        .is_err());
    assert!(l.row(&row(&l, 2, 0x2000, 0, 0, 0), 0x200).is_err());
    assert!(l.row(&row(&l, 2, 0, 0, 1, 0), 0x200).is_err());
}

#[test]
fn paging_after_a_writer_keeps_ownership_and_rechecks_later_fetches() {
    let q = RamWriterQuery {
        address: 0x200,
        from_ordinal: Some(2),
    };
    let mut l = Ledger::for_query(q);
    store(&mut l, 0x8009, 0x200);
    for _ in 0..MAX_MATCHES + 2 {
        fetch(&mut l, 0x1200, 0xe8);
    }
    assert_eq!(l.matches.len(), MAX_MATCHES);
    assert_eq!(l.known, MAX_MATCHES as u64 + 2);
    assert_eq!(l.matches[0]["fetch"]["ordinal"], 2);
    assert_eq!(l.matches[0]["last_write"]["dispatch"]["pc"], 0x8009);
    assert_eq!(json!(l.page)["skipped"], 1);
    assert_eq!(json!(l.page)["next_ordinal"], 2 + MAX_MATCHES);
    let bad = row(&l, 0, 0x200, 0xca, 0x200, 0xca);
    assert!(l.row(&bad, 0x200).is_err());
}

#[test]
fn mixed_campaign_exposes_the_owner_before_the_requested_fetch_page() {
    let mut l = Ledger::default();
    let op = row(&l, 0, 0x8000, 0x8d, 0x8000, 0x8d);
    l.row(&op, 0x200).unwrap();
    let write = row(&l, 1, 0xa00, 0xe8, 0x8000, 0x8d);
    l.row(&write, 0x200).unwrap();
    let call = row(&l, 0, 0x1a00, 0xe8, 0x1a00, 0xe8);
    let fence = |cpu, writes| Position {
        cpu,
        writes,
        services: None,
        epoch: 1,
        master: cpu + writes,
        host_write_generation: Some(0),
        model: None,
    };
    let (tail, both) = crate::bundle::wram_archive_tests::pair::<Ledger>(
        0x200,
        [fence(0, 0), fence(1, 1), fence(2, 1)],
        &[op, write].concat(),
        &call,
    );
    assert_eq!(tail["unknown"], 1);
    assert_eq!(both["known"], 1);
    let hit = &both["matches"][0];
    assert_eq!(hit["last_write"]["dispatch"]["ordinal"], 0);
    assert_eq!(hit["fetch"]["ordinal"], 1);
}
