use super::*;
use std::io::BufRead;
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};

const AUTH_ROOT: &str = "reconnect-test-root";
const AUTH_LAUNCH: &str = "launch-01arz3ndektsv4rrffq69g5fav";

#[test]
fn bridge_flushes_complete_frames_and_never_retries_a_failed_flush_on_drop() {
    #[derive(Default)]
    struct Sink {
        writes: usize,
        flushes: usize,
        bytes: Vec<u8>,
        limit: Option<usize>,
    }
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            let count = self.limit.unwrap_or(bytes.len()).min(bytes.len());
            if count == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    let mut reply = Response {
        id: 7,
        ok: true,
        result: Some(serde_json::json!({"status": "working"})),
        error: None,
    };
    let mut sink = Sink::default();
    write_response(&mut sink, &reply).unwrap();
    assert_eq!((sink.writes, sink.flushes), (1, 1));
    assert_eq!(sink.bytes.pop(), Some(b'\n'));
    assert_eq!(sink.bytes, serde_json::to_vec(&reply).unwrap());

    let mut failed = Sink {
        limit: Some(0),
        ..Sink::default()
    };
    let error = write_response(&mut failed, &reply).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!((failed.writes, failed.flushes), (1, 0));

    reply.result = Some(serde_json::json!({"data": "a\n\"b".repeat(8192)}));
    let mut short = Sink {
        limit: Some(17),
        ..Sink::default()
    };
    write_response(&mut short, &reply).unwrap();
    assert!(short.writes > 1);
    assert_eq!(short.flushes, 1);
    assert_eq!(short.bytes.pop(), Some(b'\n'));
    assert_eq!(short.bytes, serde_json::to_vec(&reply).unwrap());
}

struct ReconnectAuthEnv {
    _env: crate::test_env::EnvGuard,
    _guard: std::sync::MutexGuard<'static, ()>, // Restore the variables before unlocking.
}

impl ReconnectAuthEnv {
    fn new(port: u16) -> Self {
        let guard = crate::test_env::lock_env();
        let env = crate::test_env::EnvGuard::new(&["EMUCAP_SESSION_TOKEN", "EMUCAP_LAUNCH_ID"]);
        let front_key = crate::live::producer_auth::derive_front_key(
            AUTH_ROOT,
            crate::live::producer_auth::Boundary::Direct,
            port,
            AUTH_LAUNCH,
        )
        .unwrap();
        std::env::set_var("EMUCAP_SESSION_TOKEN", front_key);
        std::env::set_var("EMUCAP_LAUNCH_ID", AUTH_LAUNCH);
        Self {
            _guard: guard,
            _env: env,
        }
    }
}

fn accept_authenticated(
    listener: &TcpListener,
    port: u16,
    worker_result: Option<&Receiver<std::io::Result<()>>>,
) -> TcpStream {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(worker_result) = worker_result {
                    match worker_result.try_recv() {
                        Ok(Ok(())) => panic!("bridge exited before the expected reconnect"),
                        Ok(Err(error)) => panic!("bridge failed before reconnect: {error}"),
                        Err(TryRecvError::Disconnected) => {
                            panic!("bridge worker ended without a result")
                        }
                        Err(TryRecvError::Empty) => {}
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "bridge did not reconnect within the test deadline"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("bridge listener failed: {error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    crate::live::producer_auth::authenticate_listener_stream(
        stream,
        AUTH_ROOT,
        crate::live::producer_auth::Boundary::Direct,
        port,
        std::time::Instant::now() + Duration::from_secs(2),
        None,
    )
    .unwrap()
    .0
}

#[test]
fn reconnects_front_session_without_recreating_handler_state() {
    const SESSIONS: u64 = 32;
    #[cfg(unix)]
    let count_fds = || {
        let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        (0..limit)
            .filter(|fd| unsafe { libc::fcntl(*fd as libc::c_int, libc::F_GETFD) } >= 0)
            .count()
    };
    #[cfg(unix)]
    let before = count_fds();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let _auth = ReconnectAuthEnv::new(port);
    let (worker_result_tx, worker_result_rx) = mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let mut calls = 0u64;
        let result = serve_reconnecting_inner(
            port,
            "test-bridge",
            move |request| {
                calls += 1;
                Response {
                    id: request.id,
                    ok: true,
                    result: Some(serde_json::json!({"calls": calls})),
                    error: None,
                }
            },
            Some(SESSIONS as usize),
        );
        let _ = worker_result_tx.send(result);
    });

    for expected in 1..=SESSIONS {
        let mut socket = accept_authenticated(&listener, port, Some(&worker_result_rx));
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .write_all(
                format!("{{\"v\":1,\"id\":{expected},\"method\":\"status\",\"params\":{{}}}}\n")
                    .as_bytes(),
            )
            .unwrap();
        let mut response = String::new();
        BufReader::new(socket.try_clone().unwrap())
            .read_line(&mut response)
            .unwrap();
        let response: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["result"]["calls"], expected);
        drop(socket);
    }
    worker_result_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("bridge did not finish after the bounded session count")
        .unwrap();
    worker.join().unwrap();
    drop(listener);
    #[cfg(unix)]
    eprintln!(
        "{SESSIONS} bridge reconnects descriptor count: {before} -> {}",
        count_fds()
    );
}

#[test]
fn slow_backend_emits_working_before_terminal_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap();
    let client = TcpStream::connect(endpoint).unwrap();
    let (server, _) = listener.accept().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();

    let worker = std::thread::spawn(move || {
        let mut handle = move |request: Request| {
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Response {
                id: request.id,
                ok: true,
                result: Some(serde_json::json!({"status": "completed"})),
                error: None,
            }
        };
        serve_one_with_interval(server, &mut handle, Duration::from_millis(10))
    });

    let mut client = client;
    client
        .write_all(b"{\"v\":1,\"id\":7,\"method\":\"run_frames\",\"params\":{\"n\":60}}\n")
        .unwrap();
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut saw_working = false;
    let mut release_tx = Some(release_tx);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 7);
        if response["result"]["status"] == "working" {
            saw_working = true;
            if let Some(release) = release_tx.take() {
                release.send(()).unwrap();
            }
            continue;
        }
        assert_eq!(response["result"]["status"], "completed");
        break;
    }
    assert!(saw_working);
    drop(reader);
    drop(client);
    worker.join().unwrap().unwrap();
}

#[test]
fn frontend_disconnect_does_not_abandon_backend_terminal_cleanup() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap();
    let client = TcpStream::connect(endpoint).unwrap();
    let (server, _) = listener.accept().unwrap();
    let write_control = server.try_clone().unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let completed = Arc::new(AtomicBool::new(false));
    let completed_in_handler = Arc::clone(&completed);

    let worker = std::thread::spawn(move || {
        let mut handle = move |request: Request| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            completed_in_handler.store(true, Ordering::SeqCst);
            Response {
                id: request.id,
                ok: true,
                result: Some(serde_json::json!({"status": "completed"})),
                error: None,
            }
        };
        serve_one_with_interval(server, &mut handle, Duration::from_millis(10))
    });

    let mut client = client;
    client
        .write_all(b"{\"v\":1,\"id\":9,\"method\":\"press_buttons\",\"params\":{}}\n")
        .unwrap();
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // A peer FIN can still allow the final write to succeed. Close the local
    // write half so this fixture deterministically exercises transport failure
    // while a backend handler owns terminal cleanup.
    write_control.shutdown(std::net::Shutdown::Write).unwrap();
    drop(client);
    release_tx.send(()).unwrap();

    assert!(worker.join().unwrap().is_err());
    assert!(
        completed.load(Ordering::SeqCst),
        "a dead frontend must not detach a still-mutating backend handler"
    );
}

#[test]
fn backend_terminal_reply_closes_front_and_exits_instead_of_reconnecting() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let _auth = ReconnectAuthEnv::new(port);
    let worker = std::thread::spawn(move || {
        serve_reconnecting_controlled_inner(
            port,
            "test-bridge",
            |request| {
                BridgeReply::terminate_with(Response {
                    id: request.id,
                    ok: false,
                    result: None,
                    error: Some(ProtocolError {
                        kind: "bridge_error".into(),
                        message: "backend closed".into(),
                    }),
                })
            },
            || None,
            None,
        )
    });

    let mut socket = accept_authenticated(&listener, port, None);
    socket
        .write_all(b"{\"v\":1,\"id\":11,\"method\":\"status\",\"params\":{}}\n")
        .unwrap();
    let mut reader = BufReader::new(socket.try_clone().unwrap());
    let mut response = String::new();
    reader.read_line(&mut response).unwrap();
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["id"], 11);
    assert_eq!(response["error"]["kind"], "bridge_error");
    let mut eof = String::new();
    assert_eq!(reader.read_line(&mut eof).unwrap(), 0);
    worker.join().unwrap().unwrap();
}

#[test]
fn idle_front_is_closed_when_process_dependency_ends() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let _auth = ReconnectAuthEnv::new(port);
    let terminal = Arc::new(AtomicBool::new(false));
    let terminal_in_probe = Arc::clone(&terminal);
    let worker = std::thread::spawn(move || {
        serve_reconnecting_controlled_inner(
            port,
            "test-bridge",
            |request| {
                BridgeReply::continue_with(Response {
                    id: request.id,
                    ok: true,
                    result: Some(serde_json::json!({})),
                    error: None,
                })
            },
            move || {
                terminal_in_probe
                    .load(Ordering::SeqCst)
                    .then(|| "emulator exited".to_string())
            },
            None,
        )
    });

    let socket = accept_authenticated(&listener, port, None);
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    terminal.store(true, Ordering::SeqCst);
    let mut reader = BufReader::new(socket);
    let mut eof = String::new();
    assert_eq!(reader.read_line(&mut eof).unwrap(), 0);
    worker.join().unwrap().unwrap();
}
