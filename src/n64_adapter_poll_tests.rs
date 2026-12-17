use super::*;
#[test]
fn retained_history_reports_gap_and_exclusive_page_cursor() {
    let ring = (9..=12)
        .map(|sequence| Poll {
            next_dispatch: None,
            sequence,
            epoch: 1,
            tick: 18,
            replay: None,
            word: 0xa6250000,
            frame: 17,
            vi: 34,
        })
        .collect();
    let (first, last, page) = select(&ring, 3, 2).unwrap();
    assert_eq!((first, last), (9, 12));
    assert_eq!(first.saturating_sub(3 + 1), 5);
    assert_eq!(
        page.iter().map(|p| p.sequence).collect::<Vec<_>>(),
        vec![9, 10]
    );
    let (_, _, rest) = select(&ring, 10, 2).unwrap();
    assert_eq!(
        rest.iter().map(|p| p.sequence).collect::<Vec<_>>(),
        vec![11, 12]
    );
    assert!(select(&ring, 13, 1).is_err());
    assert!(select(&ring, 12, 1).unwrap().2.is_empty());
    assert_eq!(page[0].word.to_le_bytes(), [0, 0, 37, 166]);
    assert!(select(&VecDeque::new(), 0, 1).unwrap().2.is_empty());
    assert!(select(&VecDeque::new(), 1, 1).is_err());
}

#[test]
fn replay_commits_only_the_word_observed_at_the_response_and_never_crosses_epochs() {
    let mut h = PollHistory::default();
    h.queue(4, VecDeque::from([0x817f3280, 0x22110008]))
        .unwrap();
    assert_eq!(h.select_word(0, 4, 110), 0x817f3280);
    assert_eq!(h.consumed, 0);
    assert_eq!(h.commit_word(0x817f3280), Some((1, 0)));
    assert_eq!(h.select_word(0xa5, 5, 0), 0xa5);
    assert_eq!(h.commit_word(0xa5), None);
    assert_eq!(
        (h.consumed, h.replay.len(), h.disposition),
        (1, 0, "epoch_changed")
    );
    h.queue(5, VecDeque::from([0x7f802000])).unwrap();
    assert_eq!(h.select_word(0, 5, 120), 0x7f802000);
    assert!(h.commit_word(0x11223344).is_none());
    assert_eq!(
        (h.consumed, h.replay.len(), h.disposition),
        (0, 0, "response_mismatch")
    );
}

#[test]
fn joined_responses_require_complete_history_and_native_coordinates() {
    use crate::live::dispatch_recording::{Error, Fence, ResponsePosition};
    let open = Fence {
        frame: 7,
        epoch: 3,
        ordinal: 21,
        tick: 105,
    };
    let close = Fence {
        frame: 8,
        epoch: 3,
        ordinal: 26,
        tick: 122,
    };
    let start = ResponsePosition {
        count: 8,
        epoch: 3,
        tick: 90,
    };
    let end = ResponsePosition {
        count: 9,
        epoch: 3,
        tick: 120,
    };
    let mut ring = VecDeque::from([Poll {
        epoch: 3,
        sequence: 9,
        tick: 99,
        word: 0x12343210,
        replay: Some((1, 0)),
        next_dispatch: Some(23),
        frame: 7,
        vi: 14,
    }]);
    let batch = retained_events(&ring, open, close, start, end).unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|e| (e.next_ordinal, e.tick))
            .collect::<Vec<_>>(),
        [(21, 90), (23, 99), (26, 120)]
    );
    ring[0].next_dispatch = None;
    assert!(retained_events(&ring, open, close, start, end).is_err());
    ring.clear();
    assert!(matches!(
        retained_events(&ring, open, close, start, end),
        Err(Error::Loss(_))
    ));
    assert_eq!(
        retained_events(
            &ring,
            open,
            close,
            start,
            ResponsePosition { count: 8, ..end }
        )
        .unwrap()
        .len(),
        2
    );
}
