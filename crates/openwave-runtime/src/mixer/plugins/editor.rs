use super::{PluginEntry, same_chain};
use crate::mixer::{identity_error, unavailable};
use openwave_core::{
    model::Result,
    plugins::{
        PluginState,
        live::{
            Command, REQUEST_LIMIT, RESPONSE_LIMIT, Reply, STATE_LIMIT, read_frame, write_frame,
        },
    },
};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// One verified worker generation, retired before it is replaced or stopped.
/// A session permits at most one exchange at a time. Use it on a background
/// thread, where it can wait without delaying GTK or graph reconciliation.
pub struct LivePluginSession {
    endpoint: Arc<Endpoint>,
    entries: Arc<[PluginEntry]>,
}

impl LivePluginSession {
    pub fn is_current(&self) -> bool {
        self.endpoint.is_current()
    }

    pub fn request(&self, command: &Command) -> Result<Reply> {
        let target = match command {
            Command::Open { entry } | Command::Close { entry } | Command::Capture { entry } => {
                let target = self
                    .entries
                    .iter()
                    .find(|target| target.id == *entry && !target.bypassed)
                    .ok_or_else(|| identity_error("Plugin instance is absent or bypassed"))?;
                Some(target)
            }
            Command::Status => None,
        };
        let endpoint = &self.endpoint;
        let _exchange = endpoint.exchange.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => unavailable("Another plugin editor request is in progress"),
            TryLockError::Poisoned(_) => unavailable("Plugin editor connection failed"),
        })?;
        if !self.is_current() {
            return Err(identity_error("Live plugin worker changed"));
        }
        if matches!(command, Command::Open { .. }) {
            endpoint.clear_witness();
        }

        let reply = endpoint.exchange(command).map_err(|error| {
            endpoint.retire();
            unavailable(format!("Live plugin editor request failed: {error}"))
        })?;
        if !self.is_current() {
            return Err(identity_error("Live plugin worker changed"));
        }
        match (command, &reply) {
            (_, Reply::Error { .. })
            | (Command::Open { .. } | Command::Close { .. }, Reply::Done)
            | (Command::Capture { .. }, Reply::StatePending) => {}
            (Command::Status, Reply::Status { entry })
                if entry.as_ref().is_none_or(|id| {
                    self.entries
                        .iter()
                        .any(|entry| entry.id == *id && !entry.bypassed)
                }) => {}
            (Command::Capture { .. }, Reply::State { state })
                if target.is_some_and(|target| {
                    state.uid.eq_ignore_ascii_case(&target.class_id)
                        && state.state.len() <= STATE_LIMIT
                        && state.plugin_name.len() <= REQUEST_LIMIT
                }) =>
            {
                let target = target.expect("validated capture target");
                let witness = CaptureWitness {
                    id: target.id.clone(),
                    state: state.clone(),
                };
                *endpoint.witness.lock().unwrap_or_else(|p| p.into_inner()) = Some(witness);
            }
            _ => {
                endpoint.retire();
                return Err(identity_error(
                    "Invalid response from the live plugin worker",
                ));
            }
        }
        Ok(reply)
    }
}

pub(in crate::mixer) struct ReadyEditor {
    endpoint: Arc<Endpoint>,
    entries: Arc<[PluginEntry]>,
}

impl ReadyEditor {
    pub(super) fn new(endpoint: Arc<Endpoint>, entries: Arc<[PluginEntry]>) -> Self {
        Self { endpoint, entries }
    }

    pub(in crate::mixer) fn session(&self, expected: &[PluginEntry]) -> Result<LivePluginSession> {
        if !same_chain(self.entries.as_ref(), expected) || !self.endpoint.is_current() {
            return Err(identity_error("Live plugin worker changed"));
        }
        Ok(LivePluginSession {
            endpoint: self.endpoint.clone(),
            entries: self.entries.clone(),
        })
    }

    pub(in crate::mixer) fn retire(&self) {
        self.endpoint.retire();
    }
}

struct CaptureWitness {
    id: String,
    state: PluginState,
}

pub(super) struct Endpoint {
    socket: UnixStream,
    active: AtomicBool,
    exchange: Mutex<()>,
    // Independent of the transport lock. The graph thread only compares a
    // captured state already in memory and never waits on the child socket.
    witness: Mutex<Option<CaptureWitness>>,
}

impl Endpoint {
    pub(super) fn new(socket: UnixStream) -> Self {
        Self {
            socket,
            active: AtomicBool::new(true),
            exchange: Mutex::new(()),
            witness: Mutex::new(None),
        }
    }

    pub(super) fn is_current(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn retire(&self) {
        if self.active.swap(false, Ordering::AcqRel) {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
    }

    fn clear_witness(&self) {
        self.witness
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }

    fn exchange(&self, command: &Command) -> io::Result<Reply> {
        let mut io = DeadlineSocket {
            socket: &self.socket,
            deadline: Instant::now() + REQUEST_TIMEOUT,
        };
        write_frame(&mut io, REQUEST_LIMIT, command)?;
        read_frame(&mut io, RESPONSE_LIMIT)
    }

    /// Only the precise captured state of the exact entry can avoid restart.
    /// The caller checks raw input identity before asking us to consume it.
    pub(super) fn adopt_capture(&self, old: &[PluginEntry], new: &[PluginEntry]) -> bool {
        if !self.is_current() || old.len() != new.len() {
            return false;
        }
        let mut witness = self.witness.lock().unwrap_or_else(|p| p.into_inner());
        let Some(captured) = witness.as_ref() else {
            return false;
        };
        let mut changed = false;
        for (old, new) in old.iter().zip(new) {
            if old == new {
                continue;
            }
            if changed
                || old.id != captured.id
                || new.id != old.id
                || old.bypassed
                || new.bypassed
                || new.name != old.name
                || new.module != old.module
                || new.class_id != old.class_id
                || !new.parameters.is_empty()
                || new.state.as_ref() != Some(&captured.state)
            {
                return false;
            }
            changed = true;
        }
        if changed {
            witness.take();
        }
        changed
    }
}

struct DeadlineSocket<'a> {
    socket: &'a UnixStream,
    deadline: Instant,
}

impl DeadlineSocket<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "plugin worker deadline expired",
            ))
        } else {
            Ok(remaining)
        }
    }
}

impl Read for DeadlineSocket<'_> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(data)
    }
}

impl Write for DeadlineSocket<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(id: &str, state: Option<PluginState>) -> PluginEntry {
        PluginEntry {
            id: id.into(),
            name: String::new(),
            module: "/fixture.vst3".into(),
            class_id: "4F50454E574156454741494E00000001".into(),
            bypassed: false,
            parameters: [(0, 0.5)].into(),
            state,
        }
    }

    #[test]
    fn only_a_matching_worker_capture_is_adopted_once() {
        let before = vec![plugin("first", None), plugin("second", None)];
        let state = PluginState {
            uid: before[0].class_id.clone(),
            plugin_name: "Fixture".into(),
            state: vec![20, 40],
        };
        let (client, mut worker) = UnixStream::pair().unwrap();
        let worker_state = state.clone();
        let server = std::thread::spawn(move || {
            let request: Command = read_frame(&mut worker, REQUEST_LIMIT).unwrap();
            assert_eq!(
                request,
                Command::Capture {
                    entry: "second".into()
                }
            );
            write_frame(
                &mut worker,
                RESPONSE_LIMIT,
                &Reply::State {
                    state: worker_state,
                },
            )
            .unwrap();
        });
        let endpoint = Arc::new(Endpoint::new(client));
        let session = ReadyEditor::new(endpoint.clone(), before.clone().into())
            .session(&before)
            .unwrap();
        assert_eq!(
            session
                .request(&Command::Capture {
                    entry: "second".into()
                })
                .unwrap(),
            Reply::State {
                state: state.clone()
            }
        );
        server.join().unwrap();

        let mut candidate = before.clone();
        // Both copies have the same plugin class. The first entry may not use
        // the second entry's capture to suppress a necessary live restart.
        candidate[0].parameters.clear();
        candidate[0].state = Some(state.clone());
        assert!(!endpoint.adopt_capture(&before, &candidate));

        candidate[0] = before[0].clone();
        candidate[1].state = Some(state);
        assert!(!endpoint.adopt_capture(&before, &candidate));

        candidate[1].parameters.clear();
        candidate[0].bypassed = true;
        assert!(!endpoint.adopt_capture(&before, &candidate));

        candidate[0].bypassed = false;
        assert!(endpoint.adopt_capture(&before, &candidate));
        assert!(!endpoint.adopt_capture(&before, &candidate));
        endpoint.retire();
        assert!(!session.is_current());
        assert!(session.request(&Command::Status).is_err());
    }
}
