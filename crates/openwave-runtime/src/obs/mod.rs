//! OBS work belongs to its own owned thread, never the audio controller or GTK.
pub mod audio;
pub mod client;

use openwave_core::{
    model::{Mixes, OperationError, Result},
    obs_backup::ObsAudioArchive,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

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
}
pub enum Event {
    Connected(ObsAudioArchive),
    Exported(PathBuf),
    Preview(Arc<audio::RestorePreview>),
    Restored(audio::RestoreReport),
    Failed(OperationError),
    Disconnected,
}

struct Inner {
    commands: mpsc::SyncSender<Command>,
    cancelled: Arc<AtomicBool>,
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
}

/// The caller owns and must join the returned worker, after cancelling this handle.
/// Joining is deliberately not hidden in a GTK-owned handle's destructor.
pub fn launch(
    port: u16,
    password: String,
) -> Result<(Handle, async_channel::Receiver<Event>, JoinHandle<()>)> {
    let (commands, receive) = mpsc::sync_channel(1);
    let (events, updates) = async_channel::unbounded();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stopping = cancelled.clone();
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
            let connected = client::ObsClient::connect(port, &password, stopping.clone());
            drop(password);
            let mut client = match connected {
                Ok(client) => client,
                Err(error) => {
                    let _ = events.send_blocking(Event::Failed(error));
                    return;
                }
            };
            match audio::capture(&mut client) {
                Ok(archive) => {
                    let _ = events.send_blocking(Event::Connected(archive));
                }
                Err(error) => {
                    let _ = events.send_blocking(Event::Failed(error));
                    return;
                }
            }
            let mut preview = None;
            while !stopping.load(Ordering::Acquire) {
                let command = match receive.recv_timeout(Duration::from_millis(100)) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let result = match command {
                    Command::Export { destination, mixes } => {
                        audio::capture(&mut client).and_then(|mut archive| {
                            audio::bind_mixes(&mut archive, &mixes);
                            audio::write_archive(&destination, &archive)?;
                            Ok(Event::Exported(destination))
                        })
                    }
                    Command::Inspect { archive, mixes } => {
                        preview = None;
                        audio::read_archive(&archive)
                            .and_then(|archive| {
                                audio::inspect(&mut client, Arc::new(archive), &mixes)
                            })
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
                            .and_then(|_| {
                                audio::restore(&mut client, &inspection, &devices, &beforeimage)
                            })
                            .map(Event::Restored),
                        None => Err(OperationError::invalid(
                            "Preview an OBS backup before restoring it",
                        )),
                    },
                };
                let failed = result.is_err()
                    || matches!(&result, Ok(Event::Restored(report)) if !report.complete);
                let _ = events.send_blocking(result.unwrap_or_else(Event::Failed));
                if failed {
                    // A failed wire request may leave an unusable or misaligned stream.
                    // A fresh authenticated connection is required before another operation.
                    break;
                }
            }
            stopping.store(true, Ordering::Release);
            let _ = events.send_blocking(Event::Disconnected);
        })?;
    Ok((
        Handle {
            inner: Arc::new(Inner {
                commands,
                cancelled,
            }),
        },
        updates,
        worker,
    ))
}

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
