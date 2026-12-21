use super::{valid_row, Interval};

#[test]
fn ambiguous_or_absent_eligible_sources_cannot_name_a_completion() {
    let mut accept = [
        10, 25, 12, 13, 330, 1, 2, 4, 0, 0x400, 0x400, 0x401, 1, 6, 334, 0x18, 0xea000000, 4,
        0x03800000, 0x1f,
    ];
    assert!(valid_row(&accept));
    accept[9] |= 1;
    accept[10] |= 1;
    assert!(!valid_row(&accept));
    accept[13] = 0;
    assert!(valid_row(&accept));
    accept[12] = 0;
    assert!(!valid_row(&accept));
}

#[test]
fn adjacent_window_can_only_inherit_the_actual_outstanding_channel_edge() {
    let mut first = Interval::empty(0);
    first.end_sequence = 8;
    first.observed_source_updates[1][2] = Some(3);
    first.closing_dma_flags[1] = Some(0x400);
    let mut last = Interval::empty(8);
    last.opening_dma_flags[1] = Some(0x400);
    last.required_opening_sources[1][2] = Some(3);
    let mut combined = first;
    combined.extend(Interval::empty(8)).unwrap();
    combined.extend(last).unwrap();
    let mut coalesced = first;
    coalesced.observed_source_updates[1][2] = Some(0);
    assert!(coalesced.extend(last).is_err());
    last.opening_dma_flags[1] = Some(0);
    assert!(first.extend(last).is_err());
}
