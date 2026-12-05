use super::*;
use crate::soundboard::PreparedArtwork;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct ArtworkJob {
    id: CommandId,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<PreparedArtwork>>>,
}
impl Drop for ArtworkJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Controller {
    pub(super) fn start_sound_artwork(
        &mut self,
        id: CommandId,
        expected: openwave_core::soundboard::library::Sound,
        source: PathBuf,
    ) -> Result<()> {
        self.store.preferences.require_writable()?;
        if self.sound_artwork.is_some() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "A sound image import is already running",
            ));
        }
        let plan = self
            .soundboard
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?
            .plan_artwork(&expected)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("openwave-sound-image".into())
            .spawn(move || plan.prepare(&source, &cancelled))?;
        self.sound_artwork = Some(ArtworkJob {
            id,
            cancel,
            thread: Some(thread),
        });
        self.requests
            .get_mut(&id)
            .expect("accepted artwork import")
            .waiting = true;
        self.view.soundboard_artwork_import = Some(id);
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        Ok(())
    }

    pub(super) fn cancel_sound_artwork(&mut self, id: CommandId) -> Result<()> {
        let job = self
            .sound_artwork
            .as_ref()
            .filter(|job| job.id == id)
            .ok_or_else(|| OperationError::invalid("Sound image import is no longer active"))?;
        job.cancel.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn poll_sound_artwork(&mut self) {
        if !self.sound_artwork.as_ref().is_some_and(|job| {
            job.thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        }) {
            return;
        }
        let mut job = self.sound_artwork.take().unwrap();
        let result =
            job.thread.take().unwrap().join().unwrap_or_else(|_| {
                Err(OperationError::unavailable("Sound image worker panicked"))
            });
        self.view.soundboard_artwork_import = None;
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        if job.cancel.load(Ordering::Acquire) || self.frozen {
            self.finish(job.id, CommandOutcome::Cancelled);
            return;
        }
        let result = result.and_then(|prepared| {
            self.store.preferences.require_writable()?;
            let store = self
                .soundboard
                .as_mut()
                .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
            store.commit_artwork(prepared, &job.cancel)?;
            self.view.soundboard = Observation::Known(Arc::new(store.current().clone()));
            Ok(())
        });
        match result {
            Ok(()) => self.finish(
                job.id,
                CommandOutcome::Applied {
                    revision: self.view.revision,
                },
            ),
            Err(error) => {
                self.issue("soundboard-command", &error);
                self.finish(job.id, CommandOutcome::Rejected(error));
            }
        }
    }

    pub(super) fn drain_sound_artwork(&mut self) {
        if let Some(job) = self.sound_artwork.take() {
            let id = job.id;
            drop(job);
            self.view.soundboard_artwork_import = None;
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
            self.finish(id, CommandOutcome::Cancelled);
        }
    }
}
