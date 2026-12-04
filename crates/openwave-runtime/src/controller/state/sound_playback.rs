use super::*;
use crate::soundboard::{
    DecodeBudget, PlaybackCommand, PlaybackReply, PlaybackSession, PreparedPlayback, SessionEvent,
};
use openwave_core::soundboard::Clip;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct SoundShuffle {
    bags: HashMap<Option<String>, openwave_core::soundboard::ShuffleBag>,
    pending: HashMap<CommandId, (Option<String>, openwave_core::soundboard::ShuffleBag)>,
}
impl SoundShuffle {
    fn reserve(
        &mut self,
        id: CommandId,
        category: Option<String>,
        members: &[String],
        choose: impl FnMut(usize) -> usize,
    ) -> Result<String> {
        if self.pending.values().any(|(key, _)| key == &category) {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "This category is already starting a sound",
            ));
        }
        let mut next = self.bags.get(&category).cloned().unwrap_or_default();
        let sound = next
            .next(members, choose)?
            .ok_or_else(|| OperationError::unavailable("This category has no sounds"))?;
        self.pending.insert(id, (category, next));
        Ok(sound)
    }
    pub(super) fn complete(&mut self, id: CommandId, applied: bool) {
        if let Some((category, bag)) = self.pending.remove(&id) {
            if applied {
                self.bags.insert(category, bag);
            }
        }
    }
}
fn random_choice(count: usize) -> usize {
    // The first four UUID-v4 bytes are random; version/variant bits occur later.
    // Rejection avoids modulo bias, including for non-power-of-two categories.
    let bound = count as u64;
    let range = u32::MAX as u64 + 1;
    let limit = range - range % bound;
    loop {
        let uuid = uuid::Uuid::new_v4();
        let value = u32::from_be_bytes(uuid.as_bytes()[..4].try_into().unwrap()) as u64;
        if value < limit {
            return (value % bound) as usize;
        }
    }
}

struct Cached {
    asset: String,
    frames: usize,
    clip: Arc<Clip>,
    _directory: tempfile::TempDir,
}
pub(super) struct SoundPlayer {
    pub(super) session: PlaybackSession,
    target: NodeIdentity,
    cache: HashMap<String, Cached>,
    pending: Vec<(CommandId, mpsc::Receiver<Result<PlaybackReply>>)>,
    configuration: (f32, bool),
    configuration_reply: Option<mpsc::Receiver<Result<PlaybackReply>>>,
    next_progress: Instant,
}
pub(super) struct LoadJob {
    id: CommandId,
    sound: String,
    target: NodeIdentity,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<PreparedPlayback>>>,
    directory: Option<tempfile::TempDir>,
}
impl Drop for LoadJob {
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
    fn shuffle_reserves_without_consuming_failed_or_cancelled_starts() {
        let mut shuffle = SoundShuffle::default();
        let members = vec!["a".into(), "b".into()];
        assert_eq!(
            shuffle
                .reserve(CommandId(1), None, &members, |_| 0)
                .unwrap(),
            "a"
        );
        assert!(
            shuffle
                .reserve(CommandId(2), None, &members, |_| 0)
                .is_err()
        );
        shuffle.complete(CommandId(1), false);
        assert_eq!(
            shuffle
                .reserve(CommandId(3), None, &members, |_| 0)
                .unwrap(),
            "a"
        );
        shuffle.complete(CommandId(3), true);
        assert_eq!(
            shuffle
                .reserve(CommandId(4), None, &members, |_| 0)
                .unwrap(),
            "b"
        );
        shuffle.complete(CommandId(4), true);
        assert_eq!(
            shuffle
                .reserve(CommandId(5), None, &members, |_| 0)
                .unwrap(),
            "a"
        );
        shuffle.complete(CommandId(5), false);
        assert!(shuffle.reserve(CommandId(6), None, &[], |_| 0).is_err());
        assert!(shuffle.pending.is_empty());
        // A removed sound is never chosen; another category has its own cycle.
        assert_eq!(
            shuffle
                .reserve(CommandId(7), None, &["b".into()], |_| 0)
                .unwrap(),
            "b"
        );
        assert_eq!(
            shuffle
                .reserve(CommandId(8), Some("other".into()), &members, |_| 0)
                .unwrap(),
            "a"
        );
        shuffle.complete(CommandId(7), true);
        shuffle.complete(CommandId(8), false);
        assert!(shuffle.pending.is_empty());
    }
    #[test]
    fn cancelled_load_joins_before_removing_its_cache_directory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker_path = path.clone();
        let observed = Arc::new(AtomicBool::new(false));
        let worker_observed = observed.clone();
        let thread = std::thread::spawn(move || {
            while !worker_cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            worker_observed.store(worker_path.is_dir(), Ordering::Release);
            Err(OperationError::new(ErrorCode::Cancelled, "cancelled"))
        });
        drop(LoadJob {
            id: CommandId(1),
            sound: "sound".into(),
            target: NodeIdentity {
                server_cookie: 7,
                object_serial: "901".into(),
            },
            cancel,
            thread: Some(thread),
            directory: Some(directory),
        });
        assert!(observed.load(Ordering::Acquire));
        assert!(!path.exists());
    }
}
impl Controller {
    pub(super) fn shuffle_sound_category(
        &mut self,
        id: CommandId,
        category: Option<String>,
    ) -> Result<()> {
        let library = self
            .soundboard
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?
            .current();
        if category
            .as_ref()
            .is_some_and(|id| !library.categories.iter().any(|category| &category.id == id))
        {
            return Err(OperationError::unavailable("Category was removed"));
        }
        self.sound_shuffle.bags.retain(|key, _| {
            key.as_ref()
                .is_none_or(|id| library.categories.iter().any(|category| &category.id == id))
        });
        let sound = self.sound_shuffle.reserve(
            id,
            category.clone(),
            &library.category_members(category.as_deref()),
            random_choice,
        )?;
        // finish() commits only Applied replies. Rejected/cancelled loading or
        // transport admission releases the reservation without consuming a pick.
        self.start_sound_playback(id, sound)
    }
    pub(super) fn start_sound_playback(&mut self, id: CommandId, sound: String) -> Result<()> {
        let target = self.view.soundboard_output.clone().ok_or_else(|| {
            OperationError::unavailable("Select an available soundboard app channel before playing")
        })?;
        let library = self
            .soundboard
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
        let entry = library
            .current()
            .sounds
            .iter()
            .find(|entry| entry.id == sound)
            .ok_or_else(|| OperationError::invalid("Unknown sound"))?;
        if self.sound_load.is_some() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "A sound is still loading",
            ));
        }
        if self
            .sound_player
            .as_ref()
            .is_some_and(|player| player.target != target)
        {
            return Err(OperationError::unavailable(
                "Soundboard output is changing; retry after it settles",
            ));
        }
        if let Some(player) = &self.sound_player {
            if player.pending.len() >= 32 {
                return Err(OperationError::new(
                    ErrorCode::Busy,
                    "Soundboard controls are still pending",
                ));
            }
            if let Some(cached) = player
                .cache
                .get(&sound)
                .filter(|cached| cached.asset == entry.asset && cached.frames == entry.frames)
            {
                let clip = cached.clip.clone();
                return self.trigger_loaded_sound(id, &sound, clip);
            }
        }
        let plan = library.plan_playback(&sound)?;
        let root = self
            .store
            .matrix
            .path()
            .parent()
            .ok_or_else(|| OperationError::invalid("Configuration directory is unavailable"))?;
        let directory = tempfile::Builder::new()
            .prefix(".soundboard-playback-")
            .tempdir_in(root)?;
        let capacity = rustix::fs::statvfs(directory.path()).map_err(std::io::Error::from)?;
        let bytes = (capacity.f_bavail as u64)
            .saturating_mul(capacity.f_frsize as u64)
            .saturating_sub(64 * 1024 * 1024)
            .min(i64::MAX as u64 - 1);
        if bytes < 8 {
            return Err(OperationError::unavailable(
                "Not enough free space to load a sound",
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let path = directory.path().to_owned();
        let thread = std::thread::Builder::new()
            .name("openwave-sound-load".into())
            .spawn(move || {
                plan.prepare(
                    &path,
                    DecodeBudget {
                        bytes,
                        timeout: Duration::from_secs(300),
                    },
                    &cancelled,
                )
            })?;
        self.sound_load = Some(LoadJob {
            id,
            sound,
            target,
            cancel,
            thread: Some(thread),
            directory: Some(directory),
        });
        self.sync_sound_playback_view();
        self.requests
            .get_mut(&id)
            .expect("accepted playback")
            .waiting = true;
        Ok(())
    }

    fn trigger_loaded_sound(&mut self, id: CommandId, sound: &str, clip: Arc<Clip>) -> Result<()> {
        let library = self
            .soundboard
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?
            .current();
        let playback = library
            .sounds
            .iter()
            .find(|entry| entry.id == sound)
            .ok_or_else(|| OperationError::invalid("Sound was removed"))?
            .playback;
        let player = self
            .sound_player
            .as_mut()
            .ok_or_else(|| OperationError::unavailable("Soundboard session stopped"))?;
        let reply = player.session.submit(PlaybackCommand::TriggerConfigured {
            clip,
            playback,
            gain: library.gain,
            multiple: library.multiple,
        })?;
        player.pending.push((id, reply));
        player.configuration = (library.gain, library.multiple);
        self.requests
            .get_mut(&id)
            .expect("accepted playback")
            .waiting = true;
        Ok(())
    }

    pub(super) fn poll_sound_playback(&mut self) {
        let target_changed = self
            .sound_player
            .as_ref()
            .is_some_and(|player| Some(&player.target) != self.view.soundboard_output.as_ref())
            || self
                .sound_load
                .as_ref()
                .is_some_and(|job| Some(&job.target) != self.view.soundboard_output.as_ref());
        if target_changed {
            if let Err(error) = self.stop_sound_playback() {
                self.issue("soundboard-playback", error);
            }
        }
        let stopped = self.sound_player.as_ref().and_then(|player| {
            while let Some(event) = player.session.next_event() {
                if let SessionEvent::Stopped(result) = event {
                    return Some(result);
                }
            }
            None
        });
        if let Some(result) = stopped {
            if let Err(error) = result {
                self.issue("soundboard-playback", error);
            }
            if let Err(error) = self.stop_sound_playback() {
                self.issue("soundboard-playback", error);
            }
        }
        let mut completed = Vec::new();
        if let Some(player) = &mut self.sound_player {
            player.pending.retain(|(id, reply)| match reply.try_recv() {
                Ok(result) => {
                    completed.push((*id, result.map(|_| ())));
                    false
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    completed.push((
                        *id,
                        Err(OperationError::unavailable(
                            "Soundboard control worker stopped",
                        )),
                    ));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
            });
        }
        for (id, result) in completed {
            self.finish_sound_playback(id, result);
        }
        if let Err(error) = self.sync_sound_configuration() {
            self.issue("soundboard-playback", error);
            if let Err(error) = self.stop_sound_playback() {
                self.issue("soundboard-playback", error);
            }
        }
        if !self.sound_load.as_ref().is_some_and(|job| {
            job.thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        }) {
            self.sync_sound_playback_view();
            return;
        }
        let mut job = self.sound_load.take().unwrap();
        let result =
            job.thread.take().unwrap().join().unwrap_or_else(|_| {
                Err(OperationError::unavailable("Sound loading worker panicked"))
            });
        let result = result.and_then(|prepared| {
            if self.frozen || Some(&job.target) != self.view.soundboard_output.as_ref() {
                return Err(OperationError::unavailable(
                    "Soundboard destination changed while loading",
                ));
            }
            let library = self
                .soundboard
                .as_ref()
                .ok_or_else(|| OperationError::unavailable("Soundboard library is unavailable"))?;
            let (clip, _) = library.resolve_playback(prepared, &job.cancel)?;
            let entry = library
                .current()
                .sounds
                .iter()
                .find(|entry| entry.id == job.sound)
                .unwrap();
            if self.sound_player.is_none() {
                self.sound_player = Some(SoundPlayer {
                    session: PlaybackSession::spawn(job.target.clone())?,
                    target: job.target.clone(),
                    cache: HashMap::new(),
                    pending: Vec::new(),
                    configuration: (1.0, false),
                    configuration_reply: None,
                    next_progress: Instant::now(),
                });
            }
            let player = self.sound_player.as_mut().unwrap();
            // Retain at most 64 decoded clips. Active voices keep their source alive.
            if player.cache.len() >= 64 {
                let unused = player
                    .cache
                    .iter()
                    .find(|(_, cached)| Arc::strong_count(&cached.clip) == 1)
                    .map(|(id, _)| id.clone());
                if let Some(unused) = unused {
                    player.cache.remove(&unused);
                } else {
                    return Err(OperationError::new(
                        ErrorCode::Busy,
                        "All soundboard cache slots are in use",
                    ));
                }
            }
            player.cache.insert(
                job.sound.clone(),
                Cached {
                    asset: entry.asset.clone(),
                    frames: entry.frames,
                    clip: clip.clone(),
                    _directory: job.directory.take().unwrap(),
                },
            );
            self.trigger_loaded_sound(job.id, &job.sound, clip)
        });
        let id = job.id;
        drop(job);
        self.sync_sound_playback_view();
        if let Err(error) = result {
            self.finish_sound_playback(id, Err(error));
        }
    }

    fn finish_sound_playback(&mut self, id: CommandId, result: Result<()>) {
        match result {
            Ok(()) => {
                self.clear_issue("soundboard-playback");
                self.finish(
                    id,
                    CommandOutcome::Applied {
                        revision: self.view.revision,
                    },
                );
            }
            Err(error) => {
                self.issue("soundboard-playback", &error);
                self.finish(id, CommandOutcome::Rejected(error));
            }
        }
    }

    fn sync_sound_configuration(&mut self) -> Result<()> {
        let Some(player) = &mut self.sound_player else {
            return Ok(());
        };
        if let Some(reply) = &player.configuration_reply {
            match reply.try_recv() {
                Ok(result) => {
                    result?;
                    player.configuration_reply = None;
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(OperationError::unavailable(
                        "Soundboard configuration worker stopped",
                    ));
                }
            }
        }
        let Some(library) = &self.soundboard else {
            return Ok(());
        };
        let next = (library.current().gain, library.current().multiple);
        if player.configuration != next {
            match player.session.submit(PlaybackCommand::Configure {
                gain: next.0,
                multiple: next.1,
            }) {
                Ok(reply) => {
                    player.configuration = next;
                    player.configuration_reply = Some(reply);
                }
                // Coalesce newer settings while the bounded control queue drains.
                Err(error) if error.code == ErrorCode::Busy => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) fn stop_one_sound(&mut self, id: CommandId, sound: &str) -> Result<()> {
        if sound.trim().is_empty() || sound.len() > 128 || sound.contains('\0') {
            return Err(OperationError::invalid("Invalid sound identity"));
        }
        // Admit the ordered stop before cancelling a cold load, so a full queue
        // rejects the request without partially changing playback state.
        if let Some(player) = self.sound_player.as_mut() {
            if player.pending.len() >= 32 {
                return Err(OperationError::new(
                    ErrorCode::Busy,
                    "Soundboard command queue is full",
                ));
            }
            let reply = player
                .session
                .submit(PlaybackCommand::Stop(sound.to_owned()))?;
            player.pending.push((id, reply));
            self.requests.get_mut(&id).expect("accepted stop").waiting = true;
        }
        if self
            .sound_load
            .as_ref()
            .is_some_and(|job| job.sound == sound)
        {
            let job = self.sound_load.take().expect("matching load");
            let load_id = job.id;
            drop(job);
            self.finish(load_id, CommandOutcome::Cancelled);
        }
        self.sync_sound_playback_view();
        Ok(())
    }

    pub(super) fn stop_sound_playback(&mut self) -> Result<()> {
        let mut cancelled = Vec::new();
        if let Some(job) = self.sound_load.take() {
            let id = job.id;
            drop(job);
            cancelled.push(id);
        }
        let result = if let Some(mut player) = self.sound_player.take() {
            let stopped = player.session.stop();
            for (id, _) in player.pending.drain(..) {
                cancelled.push(id);
            }
            drop(player);
            stopped
        } else {
            Ok(())
        };
        self.sync_sound_playback_view();
        for id in cancelled {
            self.finish(id, CommandOutcome::Cancelled);
        }
        result
    }

    fn sync_sound_playback_view(&mut self) {
        let loading = self.sound_load.as_ref().map(|job| job.sound.clone());
        let mut voices = self
            .sound_player
            .as_ref()
            .map_or(0, |player| player.session.active_voices());
        // Position updates need not rebuild/publish the application at audio rate.
        // Voice-count changes and teardown are reflected immediately.
        let progress = if let Some(player) = &mut self.sound_player {
            if Instant::now() >= player.next_progress || voices != self.view.soundboard_voices {
                player.next_progress = Instant::now() + Duration::from_millis(100);
                Some(player.session.progress())
            } else {
                None
            }
        } else {
            Some(Vec::new())
        };
        if let Some(progress) = progress {
            // Count and positions in one published snapshot describe the same
            // rendered block, even if the output advances between reads.
            voices = progress.len();
            if *self.view.soundboard_progress != progress {
                self.view.soundboard_progress = Arc::new(progress);
                self.view.revision = self.view.revision.saturating_add(1);
                self.dirty = true;
            }
        }
        if self.view.soundboard_loading != loading || self.view.soundboard_voices != voices {
            self.view.soundboard_loading = loading;
            self.view.soundboard_voices = voices;
            self.view.revision = self.view.revision.saturating_add(1);
            self.dirty = true;
        }
    }
}
