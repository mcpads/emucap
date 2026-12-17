use super::*;

const WORD: u32 = 0x0200_0100;
const ALIAS: u32 = 0x0204_0100;
const STR: u32 = 0xe585_6000;
const RET: u32 = 0xe12f_ff1e;
const MOV: u32 = 0xe3a0_0007;

fn fence(cpu: u64, writes: u64, services: u64, master: u64) -> Position {
    Position {
        cpu,
        writes,
        services: Some(services),
        master,
        epoch: 1,
        host_write_generation: Some(0),
        model: None,
    }
}

fn fresh() -> Ledger {
    let mut l = Ledger::default();
    l.open(fence(0, 0, 0, 0));
    l
}

fn row(l: &Ledger, kind: u8, span: (u32, u32, u8), origin: (u64, u32, u8)) -> [u8; 48] {
    let (address, value, width) = span;
    let (link, source, aux) = origin;
    let mut bytes = [0; 48];
    bytes[..8].copy_from_slice(&l.order().unwrap().to_le_bytes());
    bytes[8..16].copy_from_slice(&l.cpu.to_le_bytes());
    bytes[16..24].copy_from_slice(&(l.tick + 1).to_le_bytes());
    bytes[24..32].copy_from_slice(&link.to_le_bytes());
    bytes[32..36].copy_from_slice(&address.to_le_bytes());
    bytes[36..40].copy_from_slice(&value.to_le_bytes());
    bytes[40..44].copy_from_slice(&source.to_le_bytes());
    bytes[44..47].copy_from_slice(&[kind, width, aux]);
    bytes
}

fn push(l: &mut Ledger, kind: u8, span: (u32, u32, u8), origin: (u64, u32, u8)) {
    let bytes = row(l, kind, span, origin);
    l.row(&bytes, offset(WORD)).unwrap();
}

fn first_service() -> Ledger {
    let mut l = fresh();
    push(&mut l, 0, (0x800_0000, STR, 4), (0, 0, 0));
    push(&mut l, 1, (ALIAS, RET, 4), (STR.into(), 0x800_0000, 4));
    push(&mut l, 4, (WORD, RET, 4), (1, 0, 0));
    l
}

#[test]
fn a_call_uses_the_bytes_serviced_before_a_later_store_across_a_frame() {
    let mut joined = first_service();
    let seam = fence(1, 1, 1, 3);
    let mut tail = Ledger::default();
    for l in [&mut joined, &mut tail] {
        l.open(seam);
        push(l, 1, (WORD, MOV, 4), (STR.into(), 0x800_0000, 4));
        push(l, 0, (WORD, RET, 4), (1, 0, 0));
        push(l, 4, (ALIAS, MOV, 4), (2, 0, 0));
        push(l, 0, (ALIAS, MOV, 4), (2, 0, 0));
    }
    assert_eq!(
        joined.examples[0]["service"]["bytes"][0]["writer"]["address"],
        ALIAS
    );
    assert_eq!(
        joined.examples[1]["service"]["bytes"][0]["writer"]["address"],
        WORD
    );
    assert_eq!((joined.known_bytes, joined.unknown_bytes), (8, 0));
    assert_eq!(
        (tail.known_bytes, tail.unknown_bytes, tail.inherited),
        (4, 4, 1)
    );
    assert!(tail.examples[0]["service"].is_null());
    assert!(tail.examples[1]["service"]["bytes"][0]["writer"]["dispatch"].is_null());
}

#[test]
fn partial_byte_writes_and_same_value_dma_retain_distinct_sources() {
    let mut l = fresh();
    push(&mut l, 0, (0x800_0000, 0x6001, 2), (0, 0, 0));
    push(&mut l, 1, (ALIAS, 0x2a, 1), (0x6001, 0x800_0000, 2));
    push(&mut l, 4, (WORD, 0x202a, 2), (1, 0, 0));
    push(&mut l, 0, (WORD, 0x202a, 2), (1, 0, 0));
    assert_eq!((l.known_bytes, l.unknown_bytes), (1, 1));
    assert!(l.examples[0]["service"]["bytes"][1]["writer"].is_null());
    push(&mut l, 3, (WORD, 0x4770_202a, 4), (4, 0x0800_0380, 3));
    push(&mut l, 3, (ALIAS + 2, 0x4770, 2), (5, u32::MAX, 0));
    push(&mut l, 4, (WORD, 0x4770_202a, 4), (2, 0, 0));
    push(&mut l, 0, (WORD, 0x4770_202a, 4), (2, 0, 0));
    let bytes = &l.examples[1]["service"]["bytes"];
    assert_eq!(bytes[0]["writer"]["source_kind"], "memory_read");
    assert_eq!(bytes[1]["writer"]["channel"], 3);
    assert_eq!(bytes[2]["writer"]["source_kind"], "retained_latch");
    assert!(bytes[3]["writer"]["source"].is_null());
    assert_eq!((l.dma_writes, l.cpu_writes), (2, 1));
    assert_eq!((l.known_bytes, l.unknown_bytes), (5, 1));
}

#[test]
fn restored_pipeline_slots_never_acquire_writers_from_the_future() {
    let mut l = fresh();
    push(&mut l, 3, (WORD, RET, 4), (1, 0x0800_0380, 3));
    push(&mut l, 0, (WORD, RET, 4), (0, 0, 0));
    assert_eq!((l.inherited, l.unknown_bytes), (1, 4));
    assert!(l.examples[0]["service"].is_null());
    for _ in 0..2 {
        push(&mut l, 0, (0x800_0000, STR, 4), (0, 0, 0));
    }
    assert!(l
        .row(&row(&l, 0, (WORD, RET, 4), (0, 0, 0)), 0x100)
        .is_err());
}

#[test]
fn reject_impossible_tags_unobserved_services_and_malformed_writes() {
    let code = (WORD, RET, 4);
    for (kind, span, origin) in [
        (0, code, (2, 0, 0)),
        (0, (ALIAS, RET, 4), (1, 0, 0)),
        (0, (WORD, MOV, 4), (1, 0, 0)),
        (1, code, (0, 0x800_0000, 4)),
        (1, code, (STR.into(), 0x800_0004, 4)),
        (1, (WORD + 1, RET, 4), (STR.into(), 0x800_0000, 4)),
        (2, code, (1, 0, 0)),
        (3, code, (8, 0x800_0000, 3)),
        (3, code, (0, 0x800_0000, 4)),
        (3, code, (1, 0, 0)),
        (3, (WORD, 0, 1), (1, 0x800_0000, 0)),
        (4, (WORD, RET, 2), (2, 0, 0)),
        (4, (WORD, MOV, 4), (2, 0, 0)),
        (4, code, (3, 0, 0)),
        (4, (0x300_0100, RET, 4), (2, 0, 0)),
        (5, code, (0, 0, 0)),
    ] {
        let mut l = first_service();
        assert!(
            l.row(&row(&l, kind, span, origin), 0x100).is_err(),
            "{kind} {span:?} {origin:?}"
        );
    }
    let mut l = first_service();
    push(&mut l, 0, code, (1, 0, 0));
    assert!(l.row(&row(&l, 0, code, (1, 0, 0)), 0x100).is_err());
    let mut l = first_service();
    for tag in 2..=4 {
        push(&mut l, 4, code, (tag, 0, 0));
    }
    assert!(l.row(&row(&l, 0, code, (1, 0, 0)), 0x100).is_err());
    let mut discarded = first_service();
    for _ in 0..SLOTS {
        push(&mut discarded, 0, (0x800_0000, STR, 4), (0, 0, 0));
    }
    let stale = row(&discarded, 0, code, (1, 0, 0));
    assert!(discarded.row(&stale, 0x100).is_err());
    assert!(check(0x02ff_fffc).is_ok());
    assert!(check(0x0200_0102).is_err());
    assert!(check(0x0300_0000).is_err());
}

#[test]
fn paging_starts_at_dispatch_and_can_include_a_service_before_the_cursor() {
    let query = RamWriterQuery {
        address: WORD,
        from_ordinal: Some(2),
    };
    let mut joined = Ledger::for_query(query);
    let first = fence(0, 0, 0, 0);
    joined.open(first);
    push(&mut joined, 0, (0x800_0000, STR, 4), (0, 0, 0));
    push(&mut joined, 1, (ALIAS, RET, 4), (STR.into(), 0x800_0000, 4));
    push(&mut joined, 4, (WORD, RET, 4), (1, 0, 0));
    push(&mut joined, 0, (WORD, RET, 4), (1, 0, 0));
    push(&mut joined, 4, (WORD, RET, 4), (2, 0, 0));
    joined.open(fence(2, 1, 2, 5));
    push(&mut joined, 0, (WORD, RET, 4), (2, 0, 0));
    let report = joined.report(query, first, fence(3, 1, 2, 6));
    assert_eq!(
        report["page"],
        json!({"from_ordinal":2,"skipped":1,"next_ordinal":null})
    );
    assert_eq!(report["execution_count"], 2);
    assert_eq!(report["known_bytes"], 8);
    assert_eq!(report["omitted"], 1);
    let example = &report["executions"][0];
    assert_eq!(example["ordinal"], 2);
    assert_eq!(example["service"]["tag"], 2);
    assert_eq!(example["service"]["bytes"][0]["writer"]["address"], ALIAS);
}

#[test]
fn packed_tail_needs_the_previous_window_for_the_prefetched_store() {
    let mut l = fresh();
    let mut emit = |kind, span, origin| {
        let bytes = row(&l, kind, span, origin);
        l.row(&bytes, offset(WORD)).unwrap();
        bytes
    };
    let left = [
        emit(0, (0x800_0000, STR, 4), (0, 0, 0)),
        emit(1, (ALIAS, RET, 4), (STR.into(), 0x800_0000, 4)),
        emit(4, (WORD, RET, 4), (1, 0, 0)),
    ];
    let right = [
        emit(1, (WORD, MOV, 4), (STR.into(), 0x800_0000, 4)),
        emit(0, (WORD, RET, 4), (1, 0, 0)),
    ];
    let (tail, both) = crate::bundle::wram_archive_tests::pair::<Ledger>(
        WORD,
        [fence(0, 0, 0, 0), fence(1, 1, 1, 3), fence(2, 2, 1, 5)],
        left.as_flattened(),
        right.as_flattened(),
    );
    assert_eq!(tail["unknown_bytes"], 4);
    assert_eq!(tail["fetched_before_interval"], 1);
    assert_eq!(both["known_bytes"], 4);
    let op = &both["executions"][0];
    assert_eq!(op["opcode"], RET);
    assert_eq!(op["service"]["bytes"][0]["writer"]["address"], ALIAS);
}
