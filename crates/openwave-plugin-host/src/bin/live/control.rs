use openwave_core::plugins::live::{
    Command, REQUEST_LIMIT, RESPONSE_LIMIT, Reply, STATE_LIMIT, read_frame, write_frame,
};
use openwave_plugin_host::chain::Chain;
use std::{
    io,
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
};

struct Job {
    request: Command,
    reply: SyncSender<Reply>,
}

/// Keep framing, JSON and potentially slow socket I/O off the PipeWire loop.
/// The loop accepts one job per tick and owns every plugin and window call.
pub struct Control {
    socket: UnixStream,
    jobs: Option<Receiver<Job>>,
    reader: Option<JoinHandle<()>>,
}

impl Control {
    pub fn from_stdin() -> io::Result<Self> {
        let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
        socket.peer_addr()?;
        let mut transport = socket.try_clone()?;
        let (send, jobs) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("plugin-control".into())
            .spawn(move || {
                while let Ok(request) = read_frame(&mut transport, REQUEST_LIMIT) {
                    let (reply, result) = mpsc::sync_channel(1);
                    if send.send(Job { request, reply }).is_err() {
                        break;
                    }
                    let Ok(reply) = result.recv() else { break };
                    if write_frame(&mut transport, RESPONSE_LIMIT, &reply).is_err() {
                        break;
                    }
                }
                // Close the duplex connection even though fd 0 still exists.
                let _ = transport.shutdown(Shutdown::Both);
            })?;
        Ok(Self {
            socket,
            jobs: Some(jobs),
            reader: Some(reader),
        })
    }

    /// False means the supervisor disconnected. Release any editor and leave
    /// the audio chain running until the normal supervisor teardown.
    pub fn service(&self, chain: &mut Chain) -> bool {
        let job = match self.jobs.as_ref().expect("control is running").try_recv() {
            Ok(job) => job,
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        };
        let result = match job.request {
            Command::Open { entry } => chain.open_editor(&entry).map(|()| Reply::Done),
            Command::Close { entry } => chain.close_editor(&entry).map(|()| Reply::Done),
            Command::Status => Ok(Reply::Status {
                entry: chain.editor_entry().map(str::to_owned),
            }),
            Command::Capture { entry } => {
                chain.capture_state(&entry).and_then(|state| match state {
                    None => Ok(Reply::StatePending),
                    Some(state)
                        if state.state.len() <= STATE_LIMIT
                            && state.plugin_name.len() <= REQUEST_LIMIT
                            && state.uid.len() == 32 =>
                    {
                        Ok(Reply::State { state })
                    }
                    Some(_) => Err("Invalid or oversized live plugin state".into()),
                })
            }
        };
        let reply = result.unwrap_or_else(|error| Reply::Error {
            message: error.to_string().chars().take(512).collect(),
        });
        let _ = job.reply.try_send(reply);
        true
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
        // Wake a reader waiting for a response after the PipeWire loop stopped.
        drop(self.jobs.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
