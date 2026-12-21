use super::*;

fn queued_report() -> (SavedQueue, Vec<u8>) {
    let mut raw = Vec::from(1u32.to_le_bytes());
    let mut packet = vec![0; PACKET_BYTES];
    packet[..8].copy_from_slice(&[4, 0, 0x41, 0, 0xa1, 0x30, 0x10, 0x08]);
    packet[340..344].copy_from_slice(&[8, 0, 0, 1]);
    raw.extend(&packet);
    let mut tag = vec![1, 0x30, 0x41, 0];
    tag.extend(3u64.to_le_bytes());
    tag.extend(99u64.to_le_bytes());
    tag.extend(1u64.to_le_bytes());
    let q = SavedQueue {
        version: 2,
        reports_le: "a1301008".into(),
        offset: 0,
        count: 1,
        next_source_ordinal: 4,
        tags_le: hex::encode(tag),
        raw_sha256: hex::encode(Sha256::digest(&raw)),
    };
    (q, raw)
}

#[test]
fn anchors_report_identity_to_actual_native_queue_bytes() {
    let (q, raw) = queued_report();
    q.check_bytes(&raw).unwrap();
    for i in [0, 4, 6, 8, 9, 10, 11, 344, 346] {
        let mut tampered = raw.clone();
        tampered[i] ^= 1;
        // The declared digest is internally consistent in each case.
        let mut forged = q.clone();
        forged.raw_sha256 = hex::encode(Sha256::digest(&tampered));
        assert!(forged.check_bytes(&tampered).is_err(), "offset {i}");
    }
    for i in [0, 1, 2, 4, 20] {
        let mut tag = hex::decode(&q.tags_le).unwrap();
        tag[i] = 255;
        if i == 20 {
            tag[20..28].fill(0);
        }
        let mut forged = q.clone();
        forged.tags_le = hex::encode(tag);
        assert!(forged.check_bytes(&raw).is_err(), "tag {i}");
    }
    let mut unrelated = q;
    unrelated.reports_le.clear();
    unrelated.tags_le = "00".repeat(TAG_BYTES);
    assert!(unrelated.check_bytes(&raw).is_err());
    let mut other_slot = raw;
    other_slot[4 + 342] = 1;
    unrelated.raw_sha256 = hex::encode(Sha256::digest(&other_slot));
    unrelated.check_bytes(&other_slot).unwrap();
}

#[test]
fn extracts_only_the_declared_span_through_overlapping_wrapped_backreferences() {
    let (mut q, raw) = queued_report();
    let prefix: Vec<u8> = (0..65589).map(|i| (i % 251) as u8).collect();
    // A short overlapping match expands past a complete 64 KiB history window.
    let distance = 13;
    let length = 180_000;
    let mut expanded = prefix.clone();
    for _ in 0..length {
        expanded.push(expanded[expanded.len() - distance]);
    }
    expanded.extend(&raw);
    q.offset = (expanded.len() - raw.len()) as u64;
    let mut output = QueueReadout::new(&q, expanded.len() as u64).unwrap();
    output.literals(&prefix);
    output.back_reference(distance, length);
    output.literals(&raw);
    output.verify(&q).unwrap();

    for (start, dist, len) in [
        (5usize, 1, 150_000),
        (65_540, 65535, 80_000),
        (65_540, 500, 2),
    ] {
        let mut expected = prefix[..start].to_vec();
        for _ in 0..len {
            expected.push(expected[expected.len() - dist]);
        }
        expected.extend(&raw);
        q.offset = (start - 1) as u64;
        let mut r = QueueReadout::new(&q, expected.len() as u64).unwrap();
        r.literals(&prefix[..start]);
        r.back_reference(dist, len);
        r.literals(&raw);
        assert_eq!(r.data, expected[start - 1..start - 1 + q.byte_len()]);
    }
}
