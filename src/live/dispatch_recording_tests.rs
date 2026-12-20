use super::*;

fn recording_pair(budget: Duration) -> (SinkSocket, TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let producer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    (
        SinkSocket::new(
            producer,
            Instant::now() + budget,
            RequestCancellation::default(),
        )
        .unwrap(),
        peer,
    )
}

#[test]
fn slow_recording_reader_receives_the_exact_buffered_prefix_once() {
    use std::io::Read;
    let (mut sink, mut peer) = recording_pair(Duration::from_secs(15));
    let reader = std::thread::spawn(move || {
        // Leave several poll periods with a full send buffer.
        std::thread::sleep(Duration::from_millis(350));
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).unwrap();
        bytes
    });
    const CHUNK: usize = 64 * 1024;
    for ordinal in 0..160_u8 {
        let mut batch = vec![b'a' + ordinal % 26; CHUNK];
        batch[CHUNK - 1] = b'\n';
        sink.write_all(&batch).unwrap();
    }
    assert_eq!(sink.written.events, 160);
    sink.socket.shutdown(std::net::Shutdown::Write).unwrap();
    let received = reader.join().unwrap();
    assert_eq!(received.len(), 160 * CHUNK);
    assert_eq!(received.len() as u64, sink.written.complete_bytes);
    let (batches, tail) = received.as_chunks::<CHUNK>();
    assert!(tail.is_empty());
    for (ordinal, batch) in batches.iter().enumerate() {
        assert_eq!(batch[CHUNK - 1], b'\n');
        assert!(batch[..CHUNK - 1]
            .iter()
            .all(|&b| b == b'a' + (ordinal % 26) as u8));
    }
}

#[test]
fn blocked_recording_writes_still_observe_deadline_and_cancellation() {
    let (mut sink, _peer) = recording_pair(Duration::from_millis(150));
    let start = Instant::now();
    let bytes = vec![b'x'; 65536];
    let error = (0..1024)
        .try_for_each(|_| sink.write_all(&bytes))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(sink.written.events, 0);

    let (mut sink, _peer) = recording_pair(Duration::from_secs(5));
    sink.cancellation.cancel();
    assert_eq!(
        sink.write(b"event\n").unwrap_err().to_string(),
        "recording sink cancelled"
    );
    assert_eq!(sink.written.physical, 0);
}

#[test]
fn partially_written_sink_tracks_only_complete_records() {
    let mut written = Written::default();
    written.accept(b"first");
    written.accept(b" row\nsecond row\nthi");
    assert_eq!(
        (written.events, written.complete_bytes, written.physical),
        (2, 21, 24)
    );
    written.accept(b"rd row\n");
    assert_eq!(
        (written.events, written.complete_bytes, written.physical),
        (3, 31, 31)
    );
}

struct Overflow {
    frame: u64,
    changed_epoch: bool,
    cleanup_fails: bool,
}
impl Source<1> for Overflow {
    fn profile() -> &'static Profile {
        &Profile {
            opcode: "dispatch",
            fence: "fence",
            clock: "test.cpu",
            page: 1,
            rows: 1,
        }
    }
    fn frame(&mut self) -> Result<u64> {
        Ok(self.frame)
    }
    fn position(&mut self) -> Result<Option<Fence>> {
        Ok(Some(Fence {
            frame: self.frame,
            tick: self.frame * 300,
            ordinal: self.frame * 100,
            epoch: if self.changed_epoch { self.frame } else { 1 },
        }))
    }
    fn start(&mut self, f: Fence) -> Result<Fence> {
        Ok(f)
    }
    fn step(&mut self) -> Result<()> {
        self.frame += 1;
        Ok(())
    }
    fn finish(&mut self) -> Result<(Fence, u64)> {
        Err(Error::Loss("native buffer overflow".into()))
    }
    fn page(&mut self, _: u64, _: u64) -> Result<Vec<u8>> {
        unreachable!()
    }
    fn decode(_: &[u8; 1], _: u64, _: u64) -> Result<(u64, Value)> {
        unreachable!()
    }
    fn clear(&mut self) -> Result<()> {
        Ok(())
    }
    fn set_deadline(&mut self, _: Instant) {}
    fn cleanup(&mut self) -> Result<u64> {
        if self.cleanup_fails {
            return Err(protocol("cleanup transport is poisoned"));
        }
        Ok(self.frame)
    }
}

#[test]
fn overflowing_native_buffer_accounts_only_the_independently_verified_ordinal_span() {
    use std::io::Read;
    for (changed_epoch, cleanup_fails) in [(false, false), (true, false), (false, true)] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let reader = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut output = String::new();
            stream.read_to_string(&mut output).unwrap();
            output.lines().count()
        });
        let req = Window {
            launch_id: "a".into(),
            capture_id: "b".into(),
            capability_revision: "c".into(),
            content_identity: crate::bundle::recording_manifest::ContentIdentity {
                sha1: None,
                sha256: None,
                bytes: 1,
                path_hint: None,
            },
            request_digest_sha256: "d".into(),
            frames: 1,
            warmup_frames: 0,
            origin: RecordingOrigin::NextFrameBoundary,
            save_start: None,
            poll_replay: None,
            event_classes: ["frame_boundary", "dispatch", "fence", "frame_completed"]
                .iter()
                .map(|id| EventClassIdentity {
                    id: (*id).into(),
                    contract_sha256: "0".repeat(64),
                })
                .collect(),
            event_filters: vec![],
            limits: RecordingLimits {
                max_frames: 1,
                max_events: 128,
                max_bytes: 65536,
                max_line_bytes: 2048,
                max_host_ms: 2000,
                progress_interval_ms: 10,
            },
            sink: Sink {
                endpoint,
                token: "t".into(),
            },
        };
        let (_, terminal) = record(
            &mut Overflow {
                frame: 1,
                changed_epoch,
                cleanup_fails,
            },
            &req,
            Default::default(),
            Default::default(),
        )
        .unwrap();
        assert_eq!(reader.join().unwrap(), 3); // authentication and two opening envelopes
        assert_eq!(terminal["events"], 2);
        assert_eq!(terminal["truncated"], true);
        if cleanup_fails {
            let reason = terminal["reason"].as_str().unwrap();
            assert!(reason.starts_with("native buffer overflow"));
            assert!(reason.contains("cleanup: cleanup transport is poisoned"));
            assert_eq!(terminal["cleanup"]["hooks"], "unverifiable");
        }
        if changed_epoch {
            assert_eq!(terminal["dropped"], 0);
            assert_eq!(terminal["execution_outcome"], "adapter_error");
            assert_eq!(terminal["frames"], 0);
        } else {
            assert_eq!(terminal["dropped"], 102); // 100 actual dispatches, close fence, frame-completed
            assert_eq!(terminal["execution_outcome"], "loss_detected");
            assert_eq!(terminal["frames"], 1);
        }
    }
}

#[test]
fn dolphin_saved_origin_is_independent_of_executable_entry() {
    use crate::live::recording_capability::RecordingCapabilityOrigin as Origin;
    for entry in [false, true] {
        for saved in [false, true] {
            let capability = dolphin_capability(entry, saved).unwrap();
            assert_eq!(
                capability.origins.contains(&Origin::LaunchFirstInstruction),
                entry
            );
            assert_eq!(
                capability.origins.contains(&Origin::ExternalSaveAlignment),
                saved
            );
            assert_eq!(
                capability
                    .event_classes
                    .iter()
                    .any(|class| class.id == crate::bundle::dolphin_save_boundary::FENCE),
                saved
            );
        }
    }
}

#[test]
fn dolphin_gc_si_capability_only_extends_qualified_saved_and_vi_views() {
    use crate::bundle::{gc_si, recording_manifest::PollReplayFormat};
    use crate::live::recording_capability::RecordingCapabilityOrigin as Origin;
    for entry in [false, true] {
        let base = dolphin_capability(entry, true).unwrap();
        let extended = dolphin_gc_si_capability(&base).unwrap();
        assert_eq!(extended.origins, base.origins);
        assert_eq!(extended.limits, base.limits);
        assert_eq!(extended.default_event_classes, base.default_event_classes);
        assert_eq!(
            extended.event_classes[..base.event_classes.len()],
            base.event_classes
        );
        assert_eq!(
            extended.event_classes[base.event_classes.len()..]
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            [gc_si::PUBLICATION, gc_si::FENCE]
        );
        assert_eq!(extended.poll_replay, Some(PollReplayFormat::GcSiPad0V1));
        assert_eq!(
            extended.poll_replay_origins,
            [Origin::ExternalSaveAlignment, Origin::NextFrameBoundary]
        );
        assert_ne!(extended.revision, base.revision);
        assert!(dolphin_gc_si_capability(&dolphin_capability(entry, false).unwrap()).is_err());
    }
}
