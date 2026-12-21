//! Exercise the real recording publisher and packed reader without a native host.
use super::publish::{PublishedRecording, RecordingStaging};
use super::publish_tests::complete_input;
use super::recording_archive::pack;
use super::recording_manifest::EventOrder;
use super::wram_archive::{campaign, lookup, Position, RamWriterQuery, WramLedger};
use crate::event_contracts::EventContractRegistry;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn window<L: WramLedger>(
    root: &Path,
    name: &str,
    frame: u64,
    start: Position,
    end: Position,
    rows: &[u8],
) -> PublishedRecording {
    let mut stage = RecordingStaging::prepare(root, name).unwrap();
    let reg = EventContractRegistry::builtin().unwrap();
    let mut input = complete_input(name, 1, 0);
    input.runtime.system = if start.services.is_some() {
        "gba"
    } else {
        "nes"
    }
    .into();
    input.runtime.adapter_id = "mesen2-live".into();
    input.runtime.runtime_components_sha256 = Some("55".repeat(32));
    input.event_order = Some(EventOrder::GuestEmission);
    let v = &mut input.validation;
    v.f_start = frame;
    v.f_end = frame + 1;
    v.terminal.final_frame = frame + 1;
    v.request.event_classes = reg
        .identities(["frame_boundary", L::BLOCK, L::GUARDED, "frame_completed"])
        .unwrap();
    let mut writer = stage.open_event_writer(100, 1024 * 1024, 4096).unwrap();
    let fence = |pos: Position, closing, data: &[u8]| {
        let mut value = json!(pos);
        value["closing"] = json!(closing);
        value["rows_sha256"] = json!(hex::encode(Sha256::digest(data)));
        (
            L::GUARDED,
            pos.cpu + pos.writes + pos.services.unwrap_or(0),
            value,
        )
    };
    let open = fence(start, false, &[]);
    let first = open.1;
    let events = [
        ("frame_boundary", frame, json!({})),
        open,
        (
            L::BLOCK,
            first,
            json!({"data":hex::encode(rows),"rows":rows.len()/L::SIZE,"ordinal":first}),
        ),
        fence(end, true, rows),
        ("frame_completed", frame + 1, json!({})),
    ];
    for (sequence, (class, tick, payload)) in events.into_iter().enumerate() {
        let c = reg.get(class).unwrap();
        let mut line = serde_json::to_vec(&json!({
            "sequence":sequence,"class":class,"contract_sha256":c.contract_sha256,
            "clock":{"domain":c.clock_domain,"tick":tick},"frame":frame,"payload":payload
        }))
        .unwrap();
        line.push(b'\n');
        writer.write_record(&line).unwrap();
    }
    v.terminal.counters.events = writer.events();
    v.terminal.counters.bytes = writer.bytes();
    writer.finish().unwrap();
    stage.publish(&reg, input).unwrap()
}

pub(super) fn pair<L: WramLedger>(
    address: u32,
    [open, seam, end]: [Position; 3],
    left_rows: &[u8],
    right_rows: &[u8],
) -> (Value, Value) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let left = window::<L>(root, "capture-left", 10, open, seam, left_rows);
    let right = window::<L>(root, "capture-right", 11, seam, end, right_rows);
    let archive = root.join("right.tar.zst");
    pack(&right.bundle_path, &right.manifest_sha256, &archive).unwrap();
    let query = RamWriterQuery {
        address,
        from_ordinal: Some(seam.cpu),
    };
    let tail = lookup::<L>(&archive, &right.manifest_sha256, query).unwrap();
    assert_eq!(
        tail,
        lookup::<L>(&right.bundle_path, &right.manifest_sha256, query).unwrap()
    );
    assert!(lookup::<L>(&archive, &left.manifest_sha256, query).is_err());
    let index = root.join("index.jsonl");
    let join = |path: &str, pin: &str| {
        let rows = [
            json!({"origin":"next_frame_boundary","f_start":10,"f_end":12}),
            json!({"bundle_path":"capture-left","manifest_sha256":left.manifest_sha256}),
            json!({"bundle_path":path,"manifest_sha256":pin}),
        ];
        fs::write(&index, rows.map(|r| r.to_string() + "\n").concat()).unwrap();
        campaign::<L>(&index, query)
    };
    let both = join("right.tar.zst", &right.manifest_sha256).unwrap();
    assert_eq!(both, join("capture-right", &right.manifest_sha256).unwrap());

    let edited = |p: Position| Position {
        host_write_generation: Some(1),
        ..p
    };
    let changed = window::<L>(
        root,
        "capture-edit",
        11,
        edited(seam),
        edited(end),
        right_rows,
    );
    lookup::<L>(&changed.bundle_path, &changed.manifest_sha256, query).unwrap();
    assert!(join("capture-edit", &changed.manifest_sha256)
        .unwrap_err()
        .to_string()
        .contains("native frame seam"));
    (tail, both)
}
