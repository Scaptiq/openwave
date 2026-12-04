use super::*;
use crate::soundboard::{DecodeBudget, PreparedImport};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct ImportJob {
    id: CommandId,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<PreparedImport>>>,
    // Keep the decoded cache directory alive until the result is consumed.
    _cache: tempfile::TempDir,
}
impl Drop for ImportJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dropping_import_cancels_and_joins_before_deleting_cache() {
        let cache = tempfile::tempdir().unwrap();
        let path = cache.path().to_owned();
        let observed_path = path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let cache_alive = Arc::new(AtomicBool::new(false));
        let observed_cache = cache_alive.clone();
        let thread = std::thread::spawn(move || {
            while !cancelled.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            observed_cache.store(observed_path.is_dir(), Ordering::Release);
            Err(OperationError::new(
                ErrorCode::Cancelled,
                "cancelled fixture",
            ))
        });
        let job = ImportJob {
            id: CommandId(1),
            cancel: cancel.clone(),
            thread: Some(thread),
            _cache: cache,
        };
        drop(job);
        assert!(cancel.load(Ordering::Acquire));
        assert!(cache_alive.load(Ordering::Acquire));
        assert!(!path.exists());
    }
}
impl Controller {
    pub(super) fn edit_soundboard_library(
        &mut self,
        edit: impl FnOnce(&mut openwave_core::soundboard::library::Library) -> Result<()>,
    ) -> Result<()> {
        self.store.preferences.require_writable()?;
        let store = self
            .soundboard
            .as_mut()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
        let mut next = store.current().clone();
        edit(&mut next)?;
        if &next != store.current() {
            store.save_metadata(next)?;
            self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
        }
        Ok(())
    }
    pub(super) fn edit_soundboard_settings(
        &mut self,
        gain: Option<f32>,
        multiple: Option<bool>,
    ) -> Result<()> {
        self.store.preferences.require_writable()?;
        let store = self
            .soundboard
            .as_mut()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
        let mut next = store.current().clone();
        if let Some(gain) = gain {
            next.gain = gain;
        }
        if let Some(multiple) = multiple {
            next.multiple = multiple;
        }
        if &next != store.current() {
            store.save_metadata(next)?;
            self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
        }
        Ok(())
    }
    pub(super) fn start_sound_import(
        &mut self,
        id: CommandId,
        source: PathBuf,
        name: String,
        category: Option<String>,
    ) -> Result<()> {
        self.store.preferences.require_writable()?;
        if self.sound_import.is_some() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "A sound import is already running",
            ));
        }
        let library = self
            .soundboard
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
        let plan = library.plan_import(name, category)?;
        let root = self
            .store
            .matrix
            .path()
            .parent()
            .ok_or_else(|| OperationError::invalid("Configuration directory is unavailable"))?;
        let cache = tempfile::Builder::new()
            .prefix(".soundboard-cache-")
            .tempdir_in(root)?;
        let capacity = rustix::fs::statvfs(cache.path()).map_err(std::io::Error::from)?;
        let bytes = (capacity.f_bavail as u64)
            .saturating_mul(capacity.f_frsize as u64)
            .saturating_sub(64 * 1024 * 1024)
            .min(i64::MAX as u64 - 1);
        if bytes < 8 {
            return Err(OperationError::unavailable(
                "Not enough free space to decode a sound",
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let directory = cache.path().to_owned();
        let thread = std::thread::Builder::new()
            .name("openwave-sound-import".into())
            .spawn(move || {
                plan.prepare(
                    &source,
                    &directory,
                    DecodeBudget {
                        bytes,
                        timeout: Duration::from_secs(300),
                    },
                    &cancelled,
                )
            })?;
        self.sound_import = Some(ImportJob {
            id,
            cancel,
            thread: Some(thread),
            _cache: cache,
        });
        self.requests.get_mut(&id).expect("accepted import").waiting = true;
        self.view.soundboard_import = Some(id);
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        Ok(())
    }
    pub(super) fn cancel_sound_import(&mut self, id: CommandId) -> Result<()> {
        let job = self
            .sound_import
            .as_ref()
            .filter(|job| job.id == id)
            .ok_or_else(|| OperationError::invalid("Sound import is no longer active"))?;
        job.cancel.store(true, Ordering::Release);
        Ok(())
    }
    pub(super) fn poll_sound_import(&mut self) {
        if !self.sound_import.as_ref().is_some_and(|job| {
            job.thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        }) {
            return;
        }
        let mut job = self.sound_import.take().expect("finished import");
        let result =
            job.thread.take().unwrap().join().unwrap_or_else(|_| {
                Err(OperationError::unavailable("Sound import worker panicked"))
            });
        self.view.soundboard_import = None;
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        if job.cancel.load(Ordering::Acquire) || self.frozen {
            let id = job.id;
            drop(result);
            drop(job);
            self.finish(id, CommandOutcome::Cancelled);
            return;
        }
        let result = result.and_then(|prepared| {
            self.store.preferences.require_writable()?;
            let library = self
                .soundboard
                .as_mut()
                .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
            // Metadata publication happens only here, on the serialized controller.
            let _clip = library.commit_import(prepared, &job.cancel)?;
            self.view.soundboard = Observation::Known(Arc::new(library.current().clone()));
            Ok(())
        });
        let id = job.id;
        drop(job);
        match result {
            Ok(()) => self.finish(
                id,
                CommandOutcome::Applied {
                    revision: self.view.revision,
                },
            ),
            Err(error) => self.finish(id, CommandOutcome::Rejected(error)),
        }
    }
    pub(super) fn drain_sound_import(&mut self) {
        if let Some(job) = self.sound_import.take() {
            let id = job.id;
            // Drop cancels and joins before configuration ownership can end.
            // A completed but unpublished result is discarded, never committed.
            drop(job);
            self.view.soundboard_import = None;
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
            self.finish(id, CommandOutcome::Cancelled);
        }
    }
}
