use super::*;
use std::net::TcpListener;

fn pair() -> (DeadlineStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let socket = DeadlineStream {
        stream,
        poll_timeout: Duration::from_secs(2),
        deadline: Some(Instant::now() + Duration::from_secs(10)),
    };
    (socket, peer)
}

#[test]
fn interrupted_io_retries_only_the_current_transfer() {
    let (mut socket, mut peer) = pair();
    socket.write_all(b"ab").unwrap();
    let mut attempts = 0;
    let n = socket
        .socket_io(|stream, remaining| {
            attempts += 1;
            assert!(remaining <= Duration::from_secs(2));
            if attempts <= 2 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            stream.write(b"c")
        })
        .unwrap();
    assert_eq!((attempts, n), (3, 1));
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    let mut data = Vec::new();
    peer.read_to_end(&mut data).unwrap();
    assert_eq!(data, b"abc");
}

#[test]
fn interrupted_io_cannot_restart_a_short_poll() {
    let (mut socket, _peer) = pair();
    socket.poll_timeout = Duration::from_millis(5);
    let mut attempts = 0;
    let error = socket
        .socket_io::<()>(|_, remaining| {
            attempts += 1;
            assert_eq!(attempts, 1);
            std::thread::sleep(remaining + Duration::from_millis(1));
            Err(io::ErrorKind::Interrupted.into())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn socket_io_respects_expiry_eof_and_other_errors() {
    let (mut socket, _peer) = pair();
    for kind in [
        io::ErrorKind::WouldBlock,
        io::ErrorKind::TimedOut,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::BrokenPipe,
    ] {
        let mut attempts = 0;
        let error = socket
            .socket_io::<()>(|_, _| {
                attempts += 1;
                assert_eq!(attempts, 1);
                Err(kind.into())
            })
            .unwrap_err();
        assert_eq!(error.kind(), kind);
    }
    assert_eq!(socket.socket_io(|_, _| Ok(0)).unwrap(), 0);
    socket.deadline = Some(Instant::now());
    let expired = socket.socket_io::<()>(|_, _| panic!("expired I/O touched the stream"));
    assert_eq!(expired.unwrap_err().kind(), io::ErrorKind::TimedOut);
}
