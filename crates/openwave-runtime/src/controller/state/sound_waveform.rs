use super::*;
use crate::soundboard::{DecodeBudget, PreparedWaveform};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct WaveformJob {
    id: CommandId,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<PreparedWaveform>>>,
    _cache: tempfile::TempDir,
}
impl Drop for WaveformJob {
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
    fn waveform_teardown_cancels_and_joins_before_removing_cache() {
        let cache = tempfile::tempdir().unwrap();
        let path = cache.path().to_owned();
        let worker_path = path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let saw_cache = Arc::new(AtomicBool::new(false));
        let observed = saw_cache.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            observed.store(worker_path.is_dir(), Ordering::Release);
            Err(OperationError::new(
                ErrorCode::Cancelled,
                "cancelled fixture",
            ))
        });
        drop(WaveformJob {
            id: CommandId(1),
            cancel,
            thread: Some(thread),
            _cache: cache,
        });
        assert!(saw_cache.load(Ordering::Acquire));
        assert!(!path.exists());
    }
}

impl Controller {
    pub(super) fn start_sound_waveform(
        &mut self,
        id: CommandId,
        request: String,
        sound: String,
    ) -> Result<()> {
        uuid::Uuid::parse_str(&request)
            .map_err(|_| OperationError::invalid("Invalid waveform request identity"))?;
        // Only one editor analysis is retained. A new request supersedes the old
        // one; a late close/cancel from the old editor cannot cancel the new one.
        self.drain_sound_waveform();
        self.view.soundboard_waveform = Some(Arc::new(SoundWaveformPreview {
            request,
            sound: sound.clone(),
            result: None,
        }));
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        let result =
            (|| -> Result<WaveformJob> {
                let library = self.soundboard.as_ref().ok_or_else(|| {
                    OperationError::unavailable("Soundboard library is unavailable")
                })?;
                let plan = library.plan_playback(&sound)?;
                let root = self.store.matrix.path().parent().ok_or_else(|| {
                    OperationError::invalid("Configuration directory is unavailable")
                })?;
                let cache = tempfile::Builder::new()
                    .prefix(".soundboard-waveform-")
                    .tempdir_in(root)?;
                let capacity = rustix::fs::statvfs(cache.path()).map_err(std::io::Error::from)?;
                let bytes = (capacity.f_bavail as u64)
                    .saturating_mul(capacity.f_frsize as u64)
                    .saturating_sub(64 * 1024 * 1024)
                    .min(i64::MAX as u64 - 1);
                if bytes < 8 {
                    return Err(OperationError::unavailable(
                        "Not enough free space to analyse a sound",
                    ));
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let cancelled = cancel.clone();
                let directory = cache.path().to_owned();
                let thread = std::thread::Builder::new()
                    .name("openwave-waveform".into())
                    .spawn(move || {
                        plan.prepare_waveform(
                            &directory,
                            DecodeBudget {
                                bytes,
                                timeout: Duration::from_secs(300),
                            },
                            1024,
                            &cancelled,
                        )
                    })?;
                Ok(WaveformJob {
                    id,
                    cancel,
                    thread: Some(thread),
                    _cache: cache,
                })
            })();
        match result {
            Ok(job) => {
                self.sound_waveform = Some(job);
                self.requests
                    .get_mut(&id)
                    .expect("accepted waveform")
                    .waiting = true;
                Ok(())
            }
            Err(error) => {
                Arc::make_mut(self.view.soundboard_waveform.as_mut().unwrap()).result =
                    Some(Err(error.clone()));
                Err(error)
            }
        }
    }

    pub(super) fn poll_sound_waveform(&mut self) {
        if !self.sound_waveform.as_ref().is_some_and(|job| {
            job.thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        }) {
            return;
        }
        let mut job = self.sound_waveform.take().unwrap();
        let result = job
            .thread
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(OperationError::unavailable("Waveform worker panicked")))
            .and_then(|prepared| {
                self.soundboard
                    .as_ref()
                    .ok_or_else(|| {
                        OperationError::unavailable("Soundboard library is unavailable")
                    })?
                    .resolve_waveform(prepared, &job.cancel)
            });
        let outcome = match &result {
            Ok(_) => CommandOutcome::Applied {
                revision: self.view.revision,
            },
            Err(error) => CommandOutcome::Rejected(error.clone()),
        };
        if let Some(preview) = &mut self.view.soundboard_waveform {
            Arc::make_mut(preview).result = Some(result);
        }
        let id = job.id;
        drop(job);
        self.view.revision = self.view.revision.saturating_add(1);
        self.dirty = true;
        self.finish(id, outcome);
    }

    pub(super) fn drain_sound_waveform(&mut self) {
        let cancelled = self.sound_waveform.take().map(|job| {
            let id = job.id;
            drop(job);
            id
        });
        if self.view.soundboard_waveform.take().is_some() {
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
        }
        if let Some(id) = cancelled {
            self.finish(id, CommandOutcome::Cancelled);
        }
    }
}
