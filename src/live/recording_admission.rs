//! Bounded, nonblocking admission shared by the recording event and member sinks.
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

const MAX_CANDIDATES: usize = 16;
const HANDSHAKE_BYTES: usize = 1024;
// The admitted reader also receives the event stream. Match the producer's
// batch size without changing the handshake limit. At most 16 readers wait.
const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const CANDIDATE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handshake {
    token: String,
    capture_id: String,
}

// Keep one buffer across the handshake and stream. A Winsock receive timeout
// leaves the stream in an indeterminate state. Poll only authenticated readers
// that have no bytes ready, so a quiet candidate never delays its peers.
#[cfg(windows)]
#[derive(Debug)]
pub(super) struct Input {
    socket: TcpStream,
    poll: Option<Duration>,
}

#[cfg(windows)]
impl io::Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match (self.poll, self.socket.read(buf)) {
            (Some(poll), Err(e)) if e.kind() == io::ErrorKind::WouldBlock => {
                crate::windows_socket::wait_readable(&self.socket, poll, "recording")?;
                self.socket.read(buf)
            }
            (_, result) => result,
        }
    }
}

#[cfg(not(windows))]
pub(super) type Input = TcpStream;

struct Candidate {
    reader: BufReader<Input>,
    line: Vec<u8>,
    deadline: Instant,
}

/// A deliberate stop while waiting for a producer returns `Ok(None)`.
/// Authentication deadlines and socket failures remain errors.
pub(super) fn accept_authenticated(
    listener: &TcpListener,
    token: &str,
    capture: &str,
    deadline: Instant,
    stop: &AtomicBool,
    poll: Duration,
) -> Result<Option<BufReader<Input>>, String> {
    let mut candidates = VecDeque::<Candidate>::new();
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err("recording sink authentication deadline exceeded".into());
        }
        // Limit accepts per iteration so connection floods cannot starve candidate reads.
        for _ in 0..8 {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
                    if candidates.len() == MAX_CANDIDATES {
                        candidates.pop_front();
                    }
                    #[cfg(windows)]
                    let stream = Input {
                        socket: stream,
                        poll: None,
                    };
                    candidates.push_back(Candidate {
                        reader: BufReader::with_capacity(STREAM_BUFFER_BYTES, stream),
                        line: Vec::new(),
                        deadline: deadline.min(Instant::now() + CANDIDATE_TIMEOUT),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(format!("recording sink accept failed: {e}")),
            }
        }
        for _ in 0..candidates.len() {
            let mut candidate = candidates.pop_front().unwrap();
            if Instant::now() >= candidate.deadline {
                continue;
            }
            let (consumed, complete) = match candidate.reader.fill_buf() {
                Ok([]) => continue,
                Ok(buf) => {
                    // Leave any coalesced event bytes in the reader.
                    let remaining = HANDSHAKE_BYTES - candidate.line.len();
                    let buf = &buf[..buf.len().min(remaining + 1)];
                    let end = buf.iter().position(|b| *b == b'\n');
                    let n = end.map_or(buf.len(), |index| index + 1);
                    if candidate.line.len() + n > HANDSHAKE_BYTES {
                        continue;
                    }
                    candidate.line.extend_from_slice(&buf[..n]);
                    (n, end.is_some())
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    candidates.push_back(candidate);
                    continue;
                }
                Err(_) => continue,
            };
            candidate.reader.consume(consumed);
            if complete {
                if let Ok(handshake) = serde_json::from_slice::<Handshake>(&candidate.line) {
                    if handshake.token == token && handshake.capture_id == capture {
                        #[cfg(windows)]
                        {
                            candidate.reader.get_mut().poll = Some(poll);
                        }
                        #[cfg(not(windows))]
                        {
                            let stream = candidate.reader.get_ref();
                            stream.set_nonblocking(false).map_err(|e| e.to_string())?;
                            stream
                                .set_read_timeout(Some(poll))
                                .map_err(|e| e.to_string())?;
                        }
                        return Ok(Some(candidate.reader));
                    }
                }
                // An unauthenticated peer owns no recording lifecycle or failure outcome.
            } else {
                candidates.push_back(candidate);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
#[path = "recording_admission_lifetime_tests.rs"]
mod lifetime_tests;
#[cfg(test)]
#[path = "recording_admission_tests.rs"]
mod tests;
