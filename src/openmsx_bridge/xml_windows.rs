//! Windows child stdin is a synchronous pipe. Give it a single writer so
//! the controller can still service cancellation while the child stops reading.
use std::io::{self, Write};
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

struct Command {
    wire: Vec<u8>,
    done: SyncSender<io::Result<()>>,
}

pub(super) struct CommandInput(SyncSender<Command>);

impl CommandInput {
    pub(super) fn new(mut pipe: ChildStdin) -> io::Result<Self> {
        let (send, recv) = mpsc::sync_channel::<Command>(1);
        thread::Builder::new()
            .name("openmsx-stdin".into())
            .spawn(move || {
                while let Ok(command) = recv.recv() {
                    let result = pipe.write_all(&command.wire).and_then(|_| pipe.flush());
                    let failed = result.is_err();
                    // A timed-out owner retires its exact child, which closes
                    // the read end. Never retry or acknowledge a later command.
                    if command.done.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self(send))
    }

    pub(super) fn start(&self, wire: &[u8]) -> io::Result<Receiver<io::Result<()>>> {
        let (done, receipt) = mpsc::sync_channel(1);
        self.0
            .try_send(Command {
                wire: wire.to_vec(),
                done,
            })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "openMSX writer unavailable"))?;
        Ok(receipt)
    }
}
