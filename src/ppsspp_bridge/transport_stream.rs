use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Enforce the exchange deadline inside tungstenite's partial-frame IO loops.
pub(super) struct DeadlineStream {
    pub stream: TcpStream,
    pub deadline: Option<Instant>,
    pub poll_timeout: Duration,
}

impl DeadlineStream {
    // Retry below Tungstenite, where an interrupted operation has transferred
    // no bytes. Neither the WebSocket request nor the poll interval restarts.
    fn socket_io<T>(
        &mut self,
        mut attempt: impl FnMut(&mut TcpStream, Duration) -> io::Result<T>,
    ) -> io::Result<T> {
        let start = Instant::now();
        let budget = self.remaining()?;
        let mut remaining = budget;
        while !remaining.is_zero() {
            match attempt(&mut self.stream, remaining) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    remaining = budget.saturating_sub(start.elapsed());
                }
                result => return result,
            }
        }
        Err(deadline_expired())
    }

    pub fn remaining(&self) -> io::Result<Duration> {
        match self.deadline {
            Some(deadline) => deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .map(|remaining| remaining.min(self.poll_timeout))
                .ok_or_else(deadline_expired),
            None => Ok(self.poll_timeout),
        }
    }
}

fn deadline_expired() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "PPSSPP exchange deadline expired")
}

impl std::ops::Deref for DeadlineStream {
    type Target = TcpStream;
    fn deref(&self) -> &TcpStream {
        &self.stream
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.socket_io(|stream, remaining| {
            #[cfg(windows)]
            crate::windows_socket::wait_readable(stream, remaining, "PPSSPP")?;
            #[cfg(not(windows))]
            stream.set_read_timeout(Some(remaining))?;
            stream.read(buffer)
        })
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.socket_io(|stream, remaining| {
            stream.set_write_timeout(Some(remaining))?;
            stream.write(buffer)
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket_io(|stream, remaining| {
            stream.set_write_timeout(Some(remaining))?;
            stream.flush()
        })
    }
}

#[cfg(test)]
#[path = "transport_stream_tests.rs"]
mod tests;
