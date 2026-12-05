use super::*;
use crate::soundboard::LoadedArtwork;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct ArtworkPreviewJob {
    id: CommandId,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<LoadedArtwork>>>,
}
impl Drop for ArtworkPreviewJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Controller {
    pub(super) fn start_sound_artwork_preview(
        &mut self,
        id: CommandId,
        request: String,
        sound: String,
        image: String,
    ) -> Result<()> {
        uuid::Uuid::parse_str(&request)
            .map_err(|_| OperationError::invalid("Invalid image preview request"))?;
        if image.len() != 64
            || !image
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(OperationError::invalid("Invalid image identity"));
        }
        self.drain_sound_artwork_preview();
        self.view.soundboard_artwork = Some(Arc::new(SoundArtworkPreview {
            request,
            sound: sound.clone(),
            image: image.clone(),
            result: None,
        }));
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        let result =
            (|| -> Result<ArtworkPreviewJob> {
                let store = self.soundboard.as_ref().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                if !store.current().sounds.iter().any(|entry| {
                    entry.id == sound && entry.image.as_deref() == Some(image.as_str())
                }) {
                    return Err(OperationError::unavailable(
                        "Sound image changed before loading",
                    ));
                }
                let plan = store.plan_artwork_load(&sound)?;
                let cancel = Arc::new(AtomicBool::new(false));
                let cancelled = cancel.clone();
                let thread = std::thread::Builder::new()
                    .name("openwave-image-preview".into())
                    .spawn(move || plan.prepare(&cancelled))?;
                Ok(ArtworkPreviewJob {
                    id,
                    cancel,
                    thread: Some(thread),
                })
            })();
        match result {
            Ok(job) => {
                self.sound_artwork_preview = Some(job);
                self.requests
                    .get_mut(&id)
                    .expect("accepted image preview")
                    .waiting = true;
                Ok(())
            }
            Err(error) => {
                Arc::make_mut(self.view.soundboard_artwork.as_mut().unwrap()).result =
                    Some(Err(error.clone()));
                Err(error)
            }
        }
    }

    pub(super) fn poll_sound_artwork_preview(&mut self) {
        if !self.sound_artwork_preview.as_ref().is_some_and(|job| {
            job.thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        }) {
            return;
        }
        let mut job = self.sound_artwork_preview.take().unwrap();
        let result = job
            .thread
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| {
                Err(OperationError::unavailable(
                    "Sound image preview worker panicked",
                ))
            })
            .and_then(|loaded| {
                self.soundboard
                    .as_ref()
                    .ok_or_else(|| {
                        OperationError::unavailable("Soundboard library is unavailable")
                    })?
                    .resolve_artwork(loaded, &job.cancel)
            });
        let outcome = match &result {
            Ok(_) => CommandOutcome::Applied {
                revision: self.view.revision,
            },
            Err(error) => CommandOutcome::Rejected(error.clone()),
        };
        if let Some(preview) = &mut self.view.soundboard_artwork {
            Arc::make_mut(preview).result = Some(result);
        }
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        self.finish(job.id, outcome);
    }

    pub(super) fn drain_sound_artwork_preview(&mut self) {
        let id = self.sound_artwork_preview.take().map(|job| {
            let id = job.id;
            drop(job);
            id
        });
        if self.view.soundboard_artwork.take().is_some() {
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
        }
        if let Some(id) = id {
            self.finish(id, CommandOutcome::Cancelled);
        }
    }
}
