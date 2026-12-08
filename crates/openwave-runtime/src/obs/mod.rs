//! OBS work belongs to its own owned thread, never the audio controller or GTK.
pub mod audio;
pub mod client;
pub mod history;
pub mod keyring;

use client::ObsRequest;
use openwave_core::{
    model::{ErrorCode, Mixes, OperationError, Result},
    obs_backup::ObsAudioArchive,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Neither credentials nor launch options implement Debug: passwords belong
/// only to the owned connection worker and the desktop Secret Service.
pub enum Credentials {
    Password(String),
    Keyring,
}
pub struct LaunchOptions {
    pub port: u16,
    pub credentials: Credentials,
    pub remember: bool,
    pub automatic_backups: bool,
    pub mixes: Mixes,
}

/// Passwords are intentionally neither Debug nor persisted by this command.
pub enum Command {
    Export {
        destination: PathBuf,
        mixes: Mixes,
    },
    Inspect {
        archive: PathBuf,
        mixes: Mixes,
    },
    Restore {
        devices: BTreeMap<String, String>,
        beforeimage: PathBuf,
    },
    History,
    InspectAutomatic {
        id: String,
        mixes: Mixes,
    },
    Snapshot {
        reason: history::Reason,
    },
}
pub enum Event {
    Connected(ObsAudioArchive),
    Exported(PathBuf),
    Preview(Arc<audio::RestorePreview>),
    Restored(audio::RestoreReport),
    SnapshotSaved,
    CredentialsSaved { port: u16 },
    CredentialSaveFailed(OperationError),
    History(Vec<history::Entry>),
    AutomaticFailed(OperationError),
    Waiting(OperationError),
    OperationFailed(OperationError),
    Failed(OperationError),
    Disconnected,
}

struct Inner {
    commands: mpsc::SyncSender<Command>,
    cancelled: Arc<AtomicBool>,
    configuration: Arc<Mutex<Configuration>>,
}
#[derive(Clone)]
struct Configuration {
    automatic_backups: bool,
    mixes: Mixes,
    revision: u64,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}
pub fn beforeimage_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("obs-backups")
        .join(format!("before-restore-{}.json", uuid::Uuid::new_v4())))
}
fn prepare_beforeimage(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let parent = path
        .parent()
        .ok_or_else(|| OperationError::invalid("OBS recovery backup needs a directory"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let metadata = std::fs::symlink_metadata(parent)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::getuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(OperationError::unavailable(
            "OBS recovery backup directory must be private and owned by this user",
        ));
    }
    Ok(())
}
impl Handle {
    pub fn submit(&self, command: Command) -> Result<()> {
        if self.inner.cancelled.load(Ordering::Acquire) {
            return Err(OperationError::unavailable(
                "Reconnect to OBS Studio before continuing",
            ));
        }
        self.inner
            .commands
            .try_send(command)
            .map_err(|_| OperationError::unavailable("OBS Studio is busy or disconnected"))
    }
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
    }
    /// Settings are coalesced separately from the bounded operation queue.
    pub fn configure(&self, automatic_backups: bool, mixes: Mixes) -> Result<()> {
        if self.inner.cancelled.load(Ordering::Acquire) {
            return Err(OperationError::unavailable(
                "Reconnect to OBS Studio before continuing",
            ));
        }
        let mut configuration = self
            .inner
            .configuration
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if configuration.automatic_backups != automatic_backups || configuration.mixes != mixes {
            configuration.automatic_backups = automatic_backups;
            configuration.mixes = mixes;
            configuration.revision = configuration.revision.wrapping_add(1);
        }
        Ok(())
    }
}

/// The caller owns and must join the returned worker, after cancelling this handle.
/// Joining is deliberately not hidden in a GTK-owned handle's destructor.
pub fn launch(
    port: u16,
    password: String,
) -> Result<(Handle, async_channel::Receiver<Event>, JoinHandle<()>)> {
    spawn(
        LaunchOptions {
            port,
            credentials: Credentials::Password(password),
            remember: false,
            automatic_backups: false,
            mixes: Mixes::new(),
        },
        false,
        WorkerEnvironment::default(),
    )
}

pub fn launch_configured(
    options: LaunchOptions,
) -> Result<(Handle, async_channel::Receiver<Event>, JoinHandle<()>)> {
    spawn(options, true, WorkerEnvironment::default())
}

#[derive(Clone, Copy)]
struct Timing {
    poll: Duration,
    debounce: Duration,
    fallback: Duration,
    reconnect: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(100),
            debounce: Duration::from_millis(750),
            fallback: Duration::from_secs(30),
            reconnect: Duration::from_secs(5),
        }
    }
}
#[derive(Default)]
struct WorkerEnvironment {
    // Test fixtures inject their own private directory; production resolves
    // the user's state directory lazily, never for a legacy manual launch.
    history_root: Option<PathBuf>,
    timing: Timing,
}

fn spawn(
    options: LaunchOptions,
    history_on_connect: bool,
    environment: WorkerEnvironment,
) -> Result<(Handle, async_channel::Receiver<Event>, JoinHandle<()>)> {
    let (commands, receive) = mpsc::sync_channel(1);
    let (events, updates) = async_channel::unbounded();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stopping = cancelled.clone();
    let configuration = Arc::new(Mutex::new(Configuration {
        automatic_backups: options.automatic_backups,
        mixes: options.mixes.clone(),
        revision: 0,
    }));
    let worker_configuration = configuration.clone();
    let worker = std::thread::Builder::new()
        .name("openwave-obs".into())
        .spawn(move || {
            struct Finished(Arc<AtomicBool>);
            impl Drop for Finished {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _finished = Finished(stopping.clone());
            run_worker(
                options,
                history_on_connect,
                environment,
                worker_configuration,
                &receive,
                &events,
                &stopping,
            );
            stopping.store(true, Ordering::Release);
            let _ = events.send_blocking(Event::Disconnected);
        })?;
    Ok((
        Handle {
            inner: Arc::new(Inner {
                commands,
                cancelled,
                configuration,
            }),
        },
        updates,
        worker,
    ))
}

fn configuration(shared: &Mutex<Configuration>) -> Configuration {
    shared
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

enum StoreState {
    Unopened,
    Open(history::Store),
    Failed(OperationError),
}
struct HistoryOwner {
    port: u16,
    root: Option<PathBuf>,
    state: StoreState,
}
impl HistoryOwner {
    fn store(&mut self) -> Result<&mut history::Store> {
        if matches!(self.state, StoreState::Unopened) {
            let opened = (|| {
                let root = match &self.root {
                    Some(root) => root.clone(),
                    None => crate::paths::state_dir()?
                        .join("obs-backups")
                        .join("automatic")
                        .join(self.port.to_string()),
                };
                history::Store::open(&root)
            })();
            self.state = match opened {
                Ok(store) => StoreState::Open(store),
                Err(error) => StoreState::Failed(error),
            };
        }
        match &mut self.state {
            StoreState::Open(store) => Ok(store),
            StoreState::Failed(error) => Err(error.clone()),
            StoreState::Unopened => unreachable!(),
        }
    }
    fn emit(&mut self, events: &async_channel::Sender<Event>) {
        let result = self.store().and_then(|store| store.list());
        let _ = events.send_blocking(match result {
            Ok(entries) => Event::History(entries),
            Err(error) => Event::AutomaticFailed(error),
        });
    }
    fn snapshot(&mut self, archive: &ObsAudioArchive, reason: history::Reason) -> Result<()> {
        let store = self.store()?;
        store.snapshot(archive, reason, openwave_core::VERSION)?;
        Ok(())
    }
}

fn retryable(saved: bool, error: &OperationError, cancelled: &AtomicBool) -> bool {
    saved && error.code == ErrorCode::Unavailable && !cancelled.load(Ordering::Acquire)
}

fn wait_retry(
    receive: &mpsc::Receiver<Command>,
    events: &async_channel::Sender<Event>,
    stopping: &AtomicBool,
    history: &mut HistoryOwner,
    timing: Timing,
) -> bool {
    let deadline = Instant::now() + timing.reconnect;
    while !stopping.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        match receive.recv_timeout(timing.poll.min(remaining)) {
            Ok(Command::History) => history.emit(events),
            Ok(_) => {
                let _ = events.send_blocking(Event::OperationFailed(OperationError::unavailable(
                    "Wait for OBS Studio to reconnect before continuing",
                )));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
        }
    }
    false
}

fn run_worker(
    options: LaunchOptions,
    history_on_connect: bool,
    environment: WorkerEnvironment,
    shared: Arc<Mutex<Configuration>>,
    receive: &mpsc::Receiver<Command>,
    events: &async_channel::Sender<Event>,
    stopping: &Arc<AtomicBool>,
) {
    let saved = matches!(&options.credentials, Credentials::Keyring);
    let mut manual_password = match options.credentials {
        Credentials::Password(password) => Some(password),
        Credentials::Keyring => None,
    };
    let mut remember = options.remember && !saved;
    let mut history = HistoryOwner {
        port: options.port,
        root: environment.history_root,
        state: StoreState::Unopened,
    };
    loop {
        // A saved secret exists only for this bounded connection attempt.
        // Reconnecting performs a fresh noninteractive lookup, respecting a
        // credential that was changed, deleted or locked in the meantime.
        let password = if saved {
            match keyring::lookup(options.port, stopping.clone()).and_then(|password| {
                password.ok_or_else(|| {
                    OperationError::unavailable(
                        "No OBS password is saved for this port; connect explicitly to save one",
                    )
                })
            }) {
                Ok(password) => password,
                Err(error) => {
                    let _ = events.send_blocking(Event::Failed(error));
                    return;
                }
            }
        } else {
            manual_password.take().unwrap_or_default()
        };
        let mut password = Some(password);
        let active = configuration(&shared);
        let authenticated = client::ObsClient::connect(
            options.port,
            password.as_deref().unwrap_or(""),
            stopping.clone(),
        );
        if saved || !remember {
            drop(password.take());
        }
        let connected = authenticated.and_then(|mut client| {
            client.observe_changes(active.automatic_backups)?;
            let archive = audio::capture(&mut client)?;
            Ok((client, archive))
        });
        let (mut client, mut archive) = match connected {
            Ok(connection) => connection,
            Err(error) => {
                drop(password);
                if retryable(saved, &error, stopping) {
                    let _ = events.send_blocking(Event::Waiting(error));
                    if wait_retry(receive, events, stopping, &mut history, environment.timing) {
                        continue;
                    }
                } else {
                    let _ = events.send_blocking(Event::Failed(error));
                }
                return;
            }
        };
        // Authentication alone does not establish a usable OBS audio session.
        // Save only after the first complete, consistent read succeeded.
        if remember {
            remember = false;
            match keyring::store(
                options.port,
                password.as_deref().unwrap_or(""),
                stopping.clone(),
            ) {
                Ok(()) => {
                    let _ = events.send_blocking(Event::CredentialsSaved { port: options.port });
                }
                Err(error) if error.code == ErrorCode::Cancelled => {
                    let _ = events.send_blocking(Event::Failed(error));
                    return;
                }
                Err(error) => {
                    let _ = events.send_blocking(Event::CredentialSaveFailed(error));
                }
            }
        }
        drop(password);
        if stopping.load(Ordering::Acquire) {
            return;
        }
        let active = configuration(&shared);
        if let Err(error) = client.observe_changes(active.automatic_backups) {
            let _ = events.send_blocking(Event::Failed(error));
            return;
        }
        let _ = events.send_blocking(Event::Connected(archive.clone()));
        // Connected can itself trigger a settings update on the receiver.
        // Consult the coalesced state again immediately before publication.
        let publishing = configuration(&shared);
        if publishing.automatic_backups {
            audio::bind_mixes(&mut archive, &publishing.mixes);
            if let Err(error) = history.snapshot(&archive, history::Reason::Connected) {
                let _ = events.send_blocking(Event::AutomaticFailed(error));
            }
            history.emit(events);
        } else if history_on_connect {
            history.emit(events);
        }
        match run_session(
            &mut client,
            active,
            &shared,
            receive,
            events,
            stopping,
            &mut history,
            environment.timing,
        ) {
            SessionEnd::Lost(error) if retryable(saved, &error, stopping) => {
                // The old client and its preview are dropped before waiting.
                drop(client);
                let _ = events.send_blocking(Event::Waiting(error));
                if !wait_retry(receive, events, stopping, &mut history, environment.timing) {
                    return;
                }
            }
            SessionEnd::Lost(error) => {
                let _ = events.send_blocking(Event::Failed(error));
                return;
            }
            SessionEnd::Stopped => return,
        }
    }
}

enum SessionEnd {
    Lost(OperationError),
    Stopped,
}

fn run_session(
    client: &mut client::ObsClient,
    mut active: Configuration,
    shared: &Mutex<Configuration>,
    receive: &mpsc::Receiver<Command>,
    events: &async_channel::Sender<Event>,
    stopping: &AtomicBool,
    history: &mut HistoryOwner,
    timing: Timing,
) -> SessionEnd {
    let mut preview = None;
    let mut changed = None;
    let mut fallback = Instant::now() + timing.fallback;
    while !stopping.load(Ordering::Acquire) {
        let updated = configuration(shared);
        if updated.revision != active.revision {
            if let Err(error) = client.observe_changes(updated.automatic_backups) {
                return SessionEnd::Lost(error);
            }
            if updated.automatic_backups {
                changed = Some(Instant::now());
            } else {
                changed = None;
            }
            active = updated;
        }
        let command = match receive.recv_timeout(timing.poll) {
            Ok(command) => Some(command),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(command) = command {
            let result = match command {
                Command::Export { destination, mixes } => {
                    audio::capture(client).and_then(|mut archive| {
                        audio::bind_mixes(&mut archive, &mixes);
                        audio::write_archive(&destination, &archive)?;
                        Ok(Event::Exported(destination))
                    })
                }
                Command::Inspect { archive, mixes } => {
                    preview = None;
                    audio::read_archive(&archive)
                        .and_then(|archive| audio::inspect(client, Arc::new(archive), &mixes))
                        .map(|inspection| {
                            let inspection = Arc::new(inspection);
                            preview = Some(inspection.clone());
                            Event::Preview(inspection)
                        })
                }
                Command::InspectAutomatic { id, mixes } => {
                    preview = None;
                    history
                        .store()
                        .and_then(|store| store.load(&id))
                        .and_then(|archive| audio::inspect(client, Arc::new(archive), &mixes))
                        .map(|inspection| {
                            let inspection = Arc::new(inspection);
                            preview = Some(inspection.clone());
                            Event::Preview(inspection)
                        })
                }
                Command::Restore {
                    devices,
                    beforeimage,
                } => match preview.take() {
                    Some(inspection) => prepare_beforeimage(&beforeimage)
                        .and_then(|_| audio::restore(client, &inspection, &devices, &beforeimage))
                        .map(Event::Restored),
                    None => Err(OperationError::invalid(
                        "Preview an OBS backup before restoring it",
                    )),
                },
                Command::History => history
                    .store()
                    .and_then(|store| store.list())
                    .map(Event::History),
                Command::Snapshot { reason } => audio::capture(client).and_then(|mut archive| {
                    audio::bind_mixes(&mut archive, &configuration(shared).mixes);
                    history.snapshot(&archive, reason)?;
                    Ok(Event::SnapshotSaved)
                }),
            };
            match result {
                Ok(event) => {
                    let snapshot = matches!(event, Event::SnapshotSaved);
                    let terminal = matches!(&event, Event::Restored(report) if !report.complete || report.outcome_unknown);
                    let _ = events.send_blocking(event);
                    if snapshot {
                        history.emit(events);
                    }
                    // A partial/unknown mutation is terminal even for a saved
                    // connection. Never reconnect and replay a restore.
                    if terminal {
                        return SessionEnd::Stopped;
                    }
                }
                Err(error) => {
                    preview = None;
                    if client.check().is_err() {
                        return SessionEnd::Lost(error);
                    }
                    let _ = events.send_blocking(Event::OperationFailed(error));
                }
            }
        } else {
            if let Err(error) = client.poll_idle() {
                return SessionEnd::Lost(error);
            }
            if client.take_changes() && active.automatic_backups {
                changed = Some(Instant::now());
            }
            let now = Instant::now();
            if active.automatic_backups
                && (now >= fallback
                    || changed.is_some_and(|since| now.duration_since(since) >= timing.debounce))
            {
                changed = None;
                let result = audio::capture(client).and_then(|mut archive| {
                    let current = configuration(shared);
                    // Disabling backups during a slow capture prevents its
                    // publication; an explicit Snapshot command stays explicit.
                    if current.automatic_backups {
                        audio::bind_mixes(&mut archive, &current.mixes);
                        history.snapshot(&archive, history::Reason::Changed)?;
                    }
                    Ok(())
                });
                fallback = Instant::now() + timing.fallback;
                if let Err(error) = result {
                    if client.check().is_err() {
                        return SessionEnd::Lost(error);
                    }
                    let _ = events.send_blocking(Event::AutomaticFailed(error));
                } else {
                    history.emit(events);
                }
            }
        }
        if client.take_changes() && active.automatic_backups {
            changed = Some(Instant::now());
        }
    }
    SessionEnd::Stopped
}

#[cfg(test)]
mod worker_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, time::Instant};

    #[test]
    fn dropping_last_handle_cancels_the_owned_connect_and_join_remains_with_caller() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (handle, events, worker) =
            launch(listener.local_addr().unwrap().port(), "fixture-only".into()).unwrap();
        let (_socket, _) = listener.accept().unwrap();
        assert!(!worker.is_finished());
        let started = Instant::now();
        drop(handle);
        worker.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            matches!(events.try_recv(), Ok(Event::Failed(error)) if error.code == openwave_core::model::ErrorCode::Cancelled)
        );
    }

    #[test]
    fn recovery_directory_is_private_and_never_adopts_an_existing_symlink_or_shared_directory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let private = root.path().join("private");
        prepare_beforeimage(&private.join("recovery.json")).unwrap();
        assert_eq!(std::fs::metadata(&private).unwrap().mode() & 0o777, 0o700);
        let alias = root.path().join("alias");
        symlink(&private, &alias).unwrap();
        assert!(prepare_beforeimage(&alias.join("recovery.json")).is_err());
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_beforeimage(&private.join("recovery.json")).is_err());
    }
}
