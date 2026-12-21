use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::recording_member_sink::{expect_member_eof, read_exact_bounded, MemberSinkServer};
use super::recording_sink::read_sink_line;
use crate::bundle::recording_manifest::InitialSnapshotRequest;

struct InterruptedBytes<'a> {
    data: &'a [u8],
    interrupt: bool,
    stop: Option<&'a AtomicBool>,
}

fn interrupted(data: &[u8]) -> InterruptedBytes<'_> {
    InterruptedBytes {
        data,
        interrupt: true,
        stop: None,
    }
}

impl Read for InterruptedBytes<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupt {
            self.interrupt = false;
            if let Some(stop) = self.stop {
                stop.store(true, Ordering::Release);
            }
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.interrupt = true;
        let n = buf.len().min(1);
        self.data.read(&mut buf[..n])
    }
}

#[test]
fn interrupted_sink_line_keeps_the_prefix_and_exact_limit() {
    let mut reader = BufReader::new(interrupted(b"abc\nnext\n"));
    let stop = AtomicBool::new(false);
    let end = Instant::now() + Duration::from_secs(1);
    assert_eq!(
        read_sink_line(&mut reader, 4, end, &stop).unwrap(),
        Some((b"abc\n".to_vec(), true))
    );
    assert_eq!(
        read_sink_line(&mut reader, 4, end, &stop)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn interrupted_snapshot_payload_keeps_offsets_and_reports_real_eof() {
    let mut reader = interrupted(b"\0a\xff");
    let mut data = [0; 3];
    let stop = AtomicBool::new(false);
    let end = Instant::now() + Duration::from_secs(1);
    read_exact_bounded(&mut reader, &mut data, end, &stop).unwrap();
    assert_eq!(&data, b"\0a\xff");
    let (error, got) =
        read_exact_bounded(&mut interrupted(b"xy"), &mut data, end, &stop).unwrap_err();
    assert_eq!((error.kind(), got), (io::ErrorKind::UnexpectedEof, 2));
    assert_eq!(&data[..got], b"xy");
}

#[test]
fn interrupted_snapshot_close_still_rejects_trailing_bytes() {
    let stop = AtomicBool::new(false);
    let end = Instant::now() + Duration::from_secs(1);
    expect_member_eof(&mut interrupted(b""), end, &stop).unwrap();
    assert!(expect_member_eof(&mut interrupted(b"x"), end, &stop)
        .unwrap_err()
        .contains("trailing bytes"));
}

#[test]
fn interrupted_sink_read_checks_stop_before_retrying() {
    let stop = AtomicBool::new(false);
    let end = Instant::now() + Duration::from_secs(1);
    let tail = || InterruptedBytes {
        stop: Some(&stop),
        ..interrupted(b"tail\n")
    };
    let mut reader = BufReader::new(b"prefix".as_slice().chain(tail()));
    assert_eq!(
        read_sink_line(&mut reader, 64, end, &stop).unwrap(),
        Some((b"prefix".to_vec(), false))
    );

    stop.store(false, Ordering::Release);
    let mut reader = b"xy".as_slice().chain(tail());
    let mut data = [0; 3];
    let (err, got) = read_exact_bounded(&mut reader, &mut data, end, &stop).unwrap_err();
    assert_eq!((err.kind(), got), (io::ErrorKind::TimedOut, 2));
    assert_eq!(&data, b"xy\0");

    stop.store(false, Ordering::Release);
    let mut reader = tail();
    assert!(expect_member_eof(&mut reader, end, &stop)
        .unwrap_err()
        .contains("did not close"));
    assert_eq!(reader.data, b"tail\n");
}

fn request(label: &str, length: u64) -> InitialSnapshotRequest {
    InitialSnapshotRequest {
        label: label.into(),
        memory_type: "snesWorkRam".into(),
        address: 0,
        length,
    }
}

#[test]
fn authenticated_member_sink_accepts_exact_ordered_binary_members() {
    let server = MemberSinkServer::spawn("capture-test", &[request("wram", 4)], 1000).unwrap();
    let _silent_peer = TcpStream::connect(&server.endpoint).unwrap();
    let mut wrong_peer = TcpStream::connect(&server.endpoint).unwrap();
    wrong_peer
        .write_all(b"{\"token\":\"wrong\",\"capture_id\":\"capture-test\"}\n")
        .unwrap();
    let mut stream = TcpStream::connect(&server.endpoint).unwrap();
    writeln!(
        stream,
        "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
        server.token
    )
    .unwrap();
    writeln!(stream, "{{\"label\":\"wram\",\"bytes\":4}}").unwrap();
    stream.write_all(b"A\n\0Z").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();

    let outcome = server.finish(1000);
    assert_eq!(outcome.error, None);
    assert!(outcome.partial.is_none());
    assert_eq!(outcome.members.len(), 1);
    assert_eq!(outcome.members[0].request.label, "wram");
    assert_eq!(outcome.members[0].bytes, b"A\n\0Z");
}

#[test]
fn member_sink_rejects_reordered_or_short_members() {
    let server = MemberSinkServer::spawn(
        "capture-test",
        &[request("first", 2), request("second", 2)],
        1000,
    )
    .unwrap();
    let mut stream = TcpStream::connect(&server.endpoint).unwrap();
    writeln!(
        stream,
        "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
        server.token
    )
    .unwrap();
    writeln!(stream, "{{\"label\":\"second\",\"bytes\":2}}").unwrap();
    // The invalid header is sufficient for rejection. The receiver may already
    // have closed its socket before the sender attempts another operation.
    drop(stream);

    let outcome = server.finish(1000);
    assert!(outcome.members.is_empty());
    assert!(outcome.partial.is_none());
    assert!(outcome.error.unwrap().contains("order, label, or length"));
}

#[test]
fn prearm_stop_only_suppresses_an_unused_member_listener() {
    use std::io::Read;
    use std::time::Duration;

    for (cancel, malformed) in [(true, false), (true, true), (false, false)] {
        let server = MemberSinkServer::spawn("capture-test", &[request("wram", 4)], 5000).unwrap();
        let mut stream = TcpStream::connect(&server.endpoint).unwrap();
        writeln!(
            stream,
            "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
            server.token
        )
        .unwrap();
        if malformed {
            stream.write_all(b"invalid\n").unwrap();
        }
        stream.shutdown(Shutdown::Write).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        let outcome = if cancel {
            server.cancel_unarmed()
        } else {
            server.finish(5000)
        };
        if malformed {
            assert!(outcome.error.unwrap().contains("member header JSON failed"));
        } else {
            assert_eq!(outcome.error.is_none(), cancel);
        }
    }
}

#[test]
fn member_sink_preserves_a_bounded_short_prefix_for_quarantine() {
    let server = MemberSinkServer::spawn("capture-test", &[request("wram", 4)], 1000).unwrap();
    let mut stream = TcpStream::connect(&server.endpoint).unwrap();
    writeln!(
        stream,
        "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
        server.token
    )
    .unwrap();
    writeln!(stream, "{{\"label\":\"wram\",\"bytes\":4}}").unwrap();
    stream.write_all(b"AB").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();

    let outcome = server.finish(1000);
    assert!(outcome.error.unwrap().contains("short member"));
    assert_eq!(outcome.partial.unwrap().bytes, b"AB");
}

#[test]
fn member_sink_rejects_trailing_bytes_after_the_declared_member_set() {
    let server = MemberSinkServer::spawn("capture-test", &[request("wram", 2)], 1000).unwrap();
    let mut stream = TcpStream::connect(&server.endpoint).unwrap();
    writeln!(
        stream,
        "{{\"token\":\"{}\",\"capture_id\":\"capture-test\"}}",
        server.token
    )
    .unwrap();
    writeln!(stream, "{{\"label\":\"wram\",\"bytes\":2}}").unwrap();
    stream.write_all(b"ABC").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();

    let outcome = server.finish(1000);
    assert!(outcome.error.unwrap().contains("trailing bytes"));
}
