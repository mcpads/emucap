use super::*;
use crate::nds_bridge::tests::FakeGdb;

fn row(local: u64, global: u64, tick: u64) -> Row {
    let mut bytes = [0; ROW_BYTES];
    for (part, n) in bytes[..24]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip([local, global, tick])
    {
        part.copy_from_slice(&n.to_le_bytes());
    }
    bytes
}
fn merge(arm9: [Row; 2], arm7: [Row; 2]) -> archive::Result<Vec<(u8, u64)>> {
    let g = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        ("qEmucap,tracePart:0,0,2".into(), hex::encode(arm9.concat())),
        ("qEmucap,tracePart:1,0,2".into(), hex::encode(arm7.concat())),
    ]);
    let mut bridge = NdsBridge::new(g, None, Default::default());
    let open = Position {
        frame: 10,
        epoch: 1,
        global: 9,
        ordinal: [5, 4],
        tick: [100, 102],
    };
    let close = Position {
        frame: 11,
        epoch: 1,
        global: 13,
        ordinal: [7, 6],
        tick: [120, 120],
    };
    let mut source = Producer::<_, 2> {
        bridge: &mut bridge,
        entry: None,
        open: Some(open),
        position: Some(close),
        close: Some(close),
        queued: Default::default(),
        consumed: [0; 2],
        last_tick: open.tick,
        last_global: None,
        keys: false,
        irqs: false,
        dma: false,
        dma_lifecycle: false,
        device_limit: 0,
        device_open: None,
        device_events: Default::default(),
        key_cursor: None,
        declared_keys: None,
        acquired_replay: false,
    };
    let bytes = [source.page(0, 1)?, source.page(1, 3)?].concat();
    Ok(bytes
        .as_chunks::<TAGGED>()
        .0
        .iter()
        .map(|r| (r[0], coordinates(r[1..].try_into().unwrap()).2))
        .collect())
}
#[test]
fn joint_capture_preserves_interpreter_order_across_cpu_tick_backtracking_and_pages() {
    let arm9 = [row(5, 9, 108), row(6, 12, 115)];
    let arm7 = [row(4, 10, 104), row(5, 11, 111)];
    assert_eq!(
        merge(arm9, arm7).unwrap(),
        [(0, 108), (1, 104), (1, 111), (0, 115)]
    );
    for bad in [
        [row(4, 9, 104), row(5, 11, 111)],
        [row(4, 10, 104), row(5, 12, 111)],
        [row(4, 10, 104), row(6, 11, 111)],
        [row(4, 10, 104), row(5, 11, 103)],
    ] {
        assert!(merge(arm9, bad).is_err());
    }
}

#[test]
fn only_one_standalone_or_joint_opcode_fence_pair_can_be_selected() {
    let cap =
        archive::profiles_capability(&PROFILES, 1_200_004, 1024 * 1024 * 1024, 120_000).unwrap();
    let make = |ids: &[&str]| {
        let classes: Vec<_> = ids
            .iter()
            .map(|id| {
                let c = cap.event_classes.iter().find(|c| c.id == *id).unwrap();
                json!({"id":c.id,"contract_sha256":c.contract_sha256})
            })
            .collect();
        serde_json::from_value::<archive::Window>(json!({"launch_id":"run","capture_id":"test",
            "capability_revision":cap.revision,"request_digest_sha256":"0".repeat(64),"frames":1,
            "warmup_frames":0,"origin":"next_frame_boundary","event_classes":classes,"event_filters":[],
            "content_identity":{"sha1":null,"sha256":"0".repeat(64),"bytes":1},
            "limits":{"max_frames":1,"max_events":100,"max_bytes":65536,"max_line_bytes":65536,
            "max_host_ms":30000,"progress_interval_ms":250},"sink":{"endpoint":"127.0.0.1:12031","token":"test"}
        })).unwrap()
    };
    for (index, p) in PROFILES.iter().enumerate() {
        let req = make(&["frame_boundary", p.opcode, p.fence]);
        assert_eq!(req.profile_index(&PROFILES).unwrap(), index);
        req.validate(p, &cap, Some("run")).unwrap();
        assert!(make(&["frame_boundary", p.opcode])
            .validate(p, &cap, Some("run"))
            .is_err());
    }
    assert!(
        make(&["frame_boundary", PROFILES[0].opcode, PROFILES[1].fence])
            .profile_index(&PROFILES)
            .is_err()
    );
}

#[test]
fn irq_frame_pages_require_matching_cursor_and_complete_uncancelled_transport() {
    let pos = |count| archive::ResponsePosition {
        epoch: 1,
        tick: count,
        count,
    };
    for (finish, page, cancelled) in [
        ("TRACE_LOST", None, false),
        ("2 0 1", None, false),
        ("1 1 1", None, false),
        ("1 0 0", None, false),
        ("1 0 1", None, false),        // RSP read failure
        ("1 0 1", Some("0 1"), false), // short reply
        ("1 0 1", None, true),
    ] {
        let mut replies = vec![
            ("?".into(), "S05".into()),
            ("qEmucap,irqCursor".into(), "1 0 1".into()),
            ("qEmucap,irqArchiveFinish".into(), finish.into()),
        ];
        if let Some(row) = page {
            replies.push(("qEmucap,irqArchiveRead:1,0,1".into(), row.into()));
        }
        let mut bridge = NdsBridge::new(FakeGdb::from_pairs(replies), None, Default::default());
        bridge.irq_frame_archive = true;
        if cancelled {
            let token = crate::live::link::RequestCancellation::default();
            token.cancel();
            bridge.request_cancellation = Some(token);
        }
        let result = bridge.archive_irq_frame(pos(0), pos(1));
        assert!(result.is_err(), "accepted inconsistent IRQ capture");
        if cancelled {
            assert!(matches!(result, Err(archive::Error::Cancelled)));
        }
    }
}
