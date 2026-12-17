use super::recording_capability::{recording_stream_bounds, validate_recording_class_limits};
use super::recording_sink::{SinkOutcome, SinkServer};
use super::snes_obj::{expand, CLASS, FORMAT};
use crate::bundle::event::{ClockPoint, EventEnvelope};
use crate::bundle::publish::RecordingStaging;
use crate::bundle::recording_manifest::RecordingLimits;
use crate::event_contracts::EventContractRegistry;
use serde_json::json;
use std::io::Write;
use std::net::{Shutdown, TcpStream};

fn ordinary(sequence: u64, class: &str, tick: u64, payload: serde_json::Value) -> Vec<u8> {
    let registry = EventContractRegistry::builtin().unwrap();
    let contract = registry.get(class).unwrap();
    let mut line = serde_json::to_vec(&EventEnvelope {
        sequence,
        class: class.into(),
        contract_sha256: contract.contract_sha256.clone(),
        clock: ClockPoint {
            domain: contract.clock_domain.clone(),
            tick,
        },
        frame: 1,
        payload,
    })
    .unwrap();
    line.push(b'\n');
    line
}

fn read(sequence: u64, kind: u8, address: u16, value: u8) -> Vec<u8> {
    ordinary(
        sequence,
        CLASS,
        1364,
        json!({
            "memory_kind": kind, "address": address, "value": value,
            "dot": 340, "hclock": 1364, "scanline": 0
        }),
    )
}

fn wire(first: u64, count: u16, size: usize, data: &str) -> Vec<u8> {
    format!("[\"{FORMAT}\",{first},1,1364,0,340,1364,{count},{size},\"{data}\"]\n").into_bytes()
}

#[test]
fn dense_limit_requires_both_frame_markers_and_obj_reads() {
    let classes = ["frame_boundary", CLASS, "frame_completed"];
    let (events, bytes) = recording_stream_bounds(classes.into_iter());
    assert_eq!((events, bytes), (1_000_000, 320 * 1024 * 1024));
    let mut limits = RecordingLimits {
        max_frames: 8,
        max_events: events,
        max_bytes: bytes,
        max_line_bytes: 65536,
        max_host_ms: 30000,
        progress_interval_ms: 250,
    };
    validate_recording_class_limits(&limits, classes.into_iter()).unwrap();
    for omit in classes {
        let selected = classes.into_iter().filter(|class| *class != omit);
        assert_eq!(
            recording_stream_bounds(selected.clone()),
            (100_000, 64 * 1024 * 1024)
        );
        assert!(validate_recording_class_limits(&limits, selected).is_err());
    }
    limits.max_events += 1;
    assert!(validate_recording_class_limits(&limits, classes.into_iter()).is_err());
    limits.max_events -= 1;
    limits.max_bytes += 1;
    assert!(validate_recording_class_limits(&limits, classes.into_iter()).is_err());
}

#[test]
fn every_read_in_a_full_run_survives_in_order_including_duplicates() {
    let row = read(10, 1, 65535, 255);
    let mut expected = Vec::new();
    for i in 0..256 {
        let mut value: serde_json::Value = serde_json::from_slice(&row).unwrap();
        value["sequence"] = json!(i);
        let event: EventEnvelope = serde_json::from_value(value).unwrap();
        serde_json::to_writer(&mut expected, &event).unwrap();
        expected.push(b'\n');
    }
    let block = wire(0, 256, expected.len(), &"1ffffff".repeat(256));
    let expanded = expand(&block, 0).unwrap();
    assert_eq!(expanded.reads, 256);
    assert_eq!(expanded.bytes, expected);
}

#[test]
fn reject_invalid_runs_before_any_write() {
    let bytes = read(1, 0, 512, 214).len();
    let valid = wire(1, 1, bytes, "00200d6");
    assert_eq!(expand(&valid, 1).unwrap().bytes, read(1, 0, 512, 214));
    for invalid in [
        wire(0, 1, bytes, "00200d6"),
        wire(1, 0, 0, ""),
        wire(1, 2, bytes, "00200d6"),
        wire(1, 257, 257 * bytes, &"00200d6".repeat(257)),
        wire(1, 1, bytes + 1, "00200d6"),
        wire(1, 1, bytes, "20200d6"),
        wire(1, 1, bytes, "00200g6"),
        wire(1, 1, bytes, "00200D6"),
        valid[..valid.len() - 1].to_vec(),
        vec![b' '; 2049],
    ] {
        assert!(expand(&invalid, 1).is_err(), "{invalid:?}");
    }
    for (field, value) in [
        (0, json!("unknown")),
        (2, json!(1_u64 << 53)),
        (3, json!(-1)),
        (4, json!(65536)),
        (5, json!("340")),
        (6, json!(null)),
        (8, json!(u64::MAX)),
    ] {
        let mut malformed: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        malformed[field] = value;
        assert!(expand(format!("{malformed}\n").as_bytes(), 1).is_err());
    }
}

fn send(body: &[u8], negotiated: bool, max_events: u64, max_bytes: u64) -> (SinkOutcome, Vec<u8>) {
    let root = tempfile::tempdir().unwrap();
    let mut staging = RecordingStaging::prepare(root.path(), "capture-test").unwrap();
    let limits = RecordingLimits {
        max_frames: 1,
        max_events,
        max_bytes,
        max_line_bytes: 2048,
        max_host_ms: 3000,
        progress_interval_ms: 250,
    };
    let writer = staging
        .open_event_writer(max_events, max_bytes, limits.max_line_bytes)
        .unwrap();
    let server = SinkServer::spawn(writer, "capture-test", &limits, negotiated).unwrap();
    let mut stream = TcpStream::connect(&server.endpoint).unwrap();
    writeln!(
        stream,
        "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
        server.token
    )
    .unwrap();
    stream.write_all(body).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let outcome = server.finish(limits.max_host_ms);
    (outcome, std::fs::read(staging.events_path()).unwrap())
}

#[test]
fn authenticated_mixed_stream_charges_expanded_events_and_preserves_exact_bytes() {
    let start = ordinary(0, "frame_boundary", 1, json!({}));
    let reads = [read(1, 0, 512, 214), read(2, 1, 0, 0)].concat();
    let run = wire(1, 2, reads.len(), "00200d61000000");
    let end = ordinary(3, "frame_completed", 1, json!({}));
    let body = [start.as_slice(), &run, &end].concat();
    let expected = [start.as_slice(), &reads, &end].concat();
    let (outcome, stored) = send(&body, true, 4, 4096);
    assert_eq!(stored, expected);
    assert_eq!(outcome.error, None);
    assert_eq!((outcome.events, outcome.bytes), (4, expected.len() as u64));
    assert_eq!(
        (
            outcome.first_frame,
            outcome.last_frame,
            outcome.observed_frames
        ),
        (Some(1), Some(1), 1)
    );
    let stats = outcome.obj_transport.unwrap();
    assert_eq!((stats.runs, stats.reads), (1, 2));
    assert_eq!(stats.wire_bytes, run.len() as u64);
    assert_eq!(stats.expanded_bytes, reads.len() as u64);
    let (legacy, stored) = send(&expected, true, 4, 4096);
    assert_eq!(legacy.error, None);
    assert_eq!(legacy.obj_transport, None);
    assert_eq!(stored, expected);
    for (enabled, events) in [(false, 4), (true, 2)] {
        let (failed, stored) = send(&body, enabled, events, 4096);
        assert!(failed.error.is_some());
        assert_eq!(stored, start);
    }
    let (partial, stored) = send(&body[..start.len() + run.len() - 1], true, 4, 4096);
    assert!(partial.truncated);
    assert_eq!(stored, start);
    let too_large = wire(
        0,
        10,
        10 * read(0, 0, 512, 214).len(),
        &"00200d6".repeat(10),
    );
    let (failed, stored) = send(&too_large, true, 10, 2048);
    assert!(failed.error.unwrap().contains("exceeds recording bounds"));
    assert!(stored.is_empty());
}
