//! Owns the PCM producer and output together; control callers never write audio.
use super::{PlaybackCommand, PlaybackOutput, PlaybackReply, PlaybackWorker, worker::BLOCK_FRAMES};
use openwave_core::model::{ErrorCode, NodeIdentity, OperationError, Result};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub enum SessionEvent {
    /// Helper created; this is not proof of an audible/linked output.
    TransportStarted,
    Stopped(Result<()>),
}
trait Output: Send {
    fn write(
        &mut self,
        frames: &[[f32; 2]; BLOCK_FRAMES],
        observed: Option<&NodeIdentity>,
        cancel: &AtomicBool,
    ) -> Result<()>;
    fn stop(&mut self) -> Result<()>;
}
impl Output for PlaybackOutput {
    fn write(
        &mut self,
        frames: &[[f32; 2]; BLOCK_FRAMES],
        observed: Option<&NodeIdentity>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.write_block(frames, observed, cancel, Duration::from_secs(2))
    }
    fn stop(&mut self) -> Result<()> {
        PlaybackOutput::stop(self)
    }
}
pub struct PlaybackSession {
    worker: Option<Arc<PlaybackWorker>>,
    cancel: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    voices: Arc<AtomicUsize>,
    progress: Arc<Mutex<Vec<openwave_core::soundboard::VoiceProgress>>>,
    observed: Arc<Mutex<(Instant, Option<NodeIdentity>)>>,
    thread: Option<JoinHandle<Result<()>>>,
    events: Receiver<SessionEvent>,
}
impl PlaybackSession {
    pub fn spawn(target: NodeIdentity) -> Result<Self> {
        let output_target = target.clone();
        Self::start(target, move || {
            Ok(Box::new(PlaybackOutput::spawn(output_target)?))
        })
    }
    pub fn spawn_in(paths: crate::paths::RuntimePaths, target: NodeIdentity) -> Result<Self> {
        let output_target = target.clone();
        Self::start(target, move || {
            Ok(Box::new(PlaybackOutput::spawn_in(&paths, output_target)?))
        })
    }
    fn start(
        target: NodeIdentity,
        factory: impl FnOnce() -> Result<Box<dyn Output>> + Send + 'static,
    ) -> Result<Self> {
        let worker = Arc::new(PlaybackWorker::spawn()?);
        let producer = worker.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stopping = cancel.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let ended = finished.clone();
        let voices = Arc::new(AtomicUsize::new(0));
        let active = voices.clone();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let rendered = progress.clone();
        let observed = Arc::new(Mutex::new((Instant::now(), Some(target))));
        let destination = observed.clone();
        let (send, events) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("openwave-sound-output".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let mut output = factory()?;
                    let _ = send.send(SessionEvent::TransportStarted);
                    let result = (|| -> Result<()> {
                        while !stopping.load(Ordering::Acquire) {
                            let started = Instant::now();
                            let reply = loop {
                                if stopping.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                match producer.submit(PlaybackCommand::Render) {
                                    Ok(reply) => break reply,
                                    Err(error)
                                        if error.code == ErrorCode::Busy
                                            && started.elapsed() < Duration::from_secs(2) =>
                                    {
                                        thread::sleep(Duration::from_millis(1));
                                    }
                                    Err(error) => return Err(error),
                                }
                            };
                            let reply = loop {
                                if stopping.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                match reply.recv_timeout(Duration::from_millis(10)) {
                                    Ok(reply) => break reply?,
                                    Err(mpsc::RecvTimeoutError::Timeout)
                                        if started.elapsed() < Duration::from_secs(2) => {}
                                    _ => {
                                        return Err(OperationError::unavailable(
                                            "Soundboard renderer stopped responding",
                                        ));
                                    }
                                }
                            };
                            let PlaybackReply::Audio {
                                frames,
                                active_voices,
                                progress,
                            } = reply
                            else {
                                return Err(OperationError::unavailable(
                                    "Unexpected soundboard render response",
                                ));
                            };
                            let (at, observed) = destination
                                .lock()
                                .map_err(|_| {
                                    OperationError::unavailable(
                                        "Soundboard destination lock failed",
                                    )
                                })?
                                .clone();
                            output.write(
                                &frames,
                                if at.elapsed() < Duration::from_secs(3) {
                                    observed.as_ref()
                                } else {
                                    None
                                },
                                &stopping,
                            )?;
                            active.store(active_voices, Ordering::Release);
                            *rendered.lock().unwrap_or_else(|poison| poison.into_inner()) =
                                progress;
                        }
                        Ok(())
                    })();
                    let stopped = output.stop();
                    // Cancellation is normal teardown, but cleanup errors remain failures.
                    let result = if stopping.load(Ordering::Acquire) {
                        Ok(())
                    } else {
                        result
                    };
                    result.and(stopped)
                })();
                active.store(0, Ordering::Release);
                rendered
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clear();
                ended.store(true, Ordering::Release);
                let _ = send.send(SessionEvent::Stopped(result.clone()));
                result
            })?;
        Ok(Self {
            worker: Some(worker),
            cancel,
            finished,
            voices,
            progress,
            observed,
            thread: Some(thread),
            events,
        })
    }
    /// Feed each current graph observation, including None on unknown/removed
    /// destinations. An observation older than three seconds is not reused.
    pub fn observe_target(&self, target: Option<NodeIdentity>) -> Result<()> {
        *self
            .observed
            .lock()
            .map_err(|_| OperationError::unavailable("Soundboard destination lock failed"))? =
            (Instant::now(), target);
        Ok(())
    }
    pub fn submit(&self, command: PlaybackCommand) -> Result<Receiver<Result<PlaybackReply>>> {
        if matches!(command, PlaybackCommand::Render) {
            return Err(OperationError::invalid("Session owns render requests"));
        }
        if self.cancel.load(Ordering::Acquire) || self.finished.load(Ordering::Acquire) {
            return Err(OperationError::unavailable("Soundboard session stopped"));
        }
        self.worker
            .as_ref()
            .ok_or_else(|| OperationError::unavailable("Soundboard session stopped"))?
            .submit(command)
    }
    pub fn active_voices(&self) -> usize {
        self.voices.load(Ordering::Acquire)
    }
    pub fn progress(&self) -> Vec<openwave_core::soundboard::VoiceProgress> {
        self.progress
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
    pub fn next_event(&self) -> Option<SessionEvent> {
        match self.events.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Disconnected)
                if !self.finished.swap(true, Ordering::AcqRel) =>
            {
                Some(SessionEvent::Stopped(Err(OperationError::unavailable(
                    "Soundboard output worker exited without a result",
                ))))
            }
            _ => None,
        }
    }
    pub fn stop(&mut self) -> Result<()> {
        self.cancel.store(true, Ordering::Release);
        let output = self
            .thread
            .take()
            .map(|thread| {
                thread.join().unwrap_or_else(|_| {
                    Err(OperationError::unavailable(
                        "Soundboard output worker panicked",
                    ))
                })
            })
            .unwrap_or(Ok(()));
        let renderer = if let Some(worker) = self.worker.take() {
            Arc::try_unwrap(worker)
                .map_err(|_| OperationError::unavailable("Soundboard renderer still has an owner"))?
                .shutdown()
        } else {
            Ok(())
        };
        output.and(renderer)
    }
}
impl Drop for PlaybackSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::soundboard::{Clip, Playback, PlaybackMode};
    struct Sink {
        target: NodeIdentity,
        blocks: mpsc::SyncSender<Box<[[f32; 2]; BLOCK_FRAMES]>>,
        stopped: Arc<AtomicBool>,
    }
    impl Output for Sink {
        fn write(
            &mut self,
            frames: &[[f32; 2]; BLOCK_FRAMES],
            observed: Option<&NodeIdentity>,
            cancel: &AtomicBool,
        ) -> Result<()> {
            if observed != Some(&self.target) {
                return Err(OperationError::unavailable("fixture target lost"));
            }
            let mut block = Box::new(*frames);
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(OperationError::unavailable("fixture cancelled"));
                }
                match self.blocks.try_send(block) {
                    Ok(()) => return Ok(()),
                    Err(mpsc::TrySendError::Full(pending)) => block = pending,
                    Err(_) => return Err(OperationError::unavailable("fixture receiver closed")),
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        fn stop(&mut self) -> Result<()> {
            self.stopped.store(true, Ordering::Release);
            Ok(())
        }
    }
    fn fixture() -> (
        PlaybackSession,
        Receiver<Box<[[f32; 2]; BLOCK_FRAMES]>>,
        Arc<AtomicBool>,
    ) {
        let target = NodeIdentity {
            server_cookie: 7,
            object_serial: "901".into(),
        };
        let (blocks, receive) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let sink = Sink {
            target: target.clone(),
            blocks,
            stopped: stopped.clone(),
        };
        (
            PlaybackSession::start(target, move || Ok(Box::new(sink))).unwrap(),
            receive,
            stopped,
        )
    }
    #[test]
    fn session_pumps_controls_and_stop_interrupts_output_backpressure() {
        let (mut session, blocks, stopped) = fixture();
        let clip = Arc::new(Clip::new("loop".into(), vec![[0.25, -0.5]; 48]).unwrap());
        session
            .submit(PlaybackCommand::Trigger {
                clip,
                playback: Playback {
                    mode: PlaybackMode::Loop,
                    start: 0,
                    end: 48,
                    fade_in: 0,
                    fade_out: 0,
                    gain: 0.5,
                },
            })
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let mut audible = false;
        for _ in 0..5 {
            let block = blocks.recv_timeout(Duration::from_secs(2)).unwrap();
            if block[0] != [0.0; 2] {
                assert!(block.iter().all(|frame| *frame == [0.125, -0.25]));
                audible = true;
                break;
            }
        }
        assert!(audible);
        // Leave the output receiver unread so its bounded queue blocks the pump.
        let start = Instant::now();
        session.stop().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(stopped.load(Ordering::Acquire));
        assert_eq!(session.active_voices(), 0);
        assert!(session.progress().is_empty());
        assert!(session.submit(PlaybackCommand::StopAll).is_err());
        session.stop().unwrap();
    }
    #[test]
    fn losing_destination_stops_the_session_and_rejects_late_triggers() {
        let (mut session, blocks, stopped) = fixture();
        session.observe_target(None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = loop {
            while blocks.try_recv().is_ok() {}
            if let Some(SessionEvent::Stopped(result)) = session.next_event() {
                break result.unwrap_err();
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        };
        assert!(error.message.contains("target lost"));
        assert!(stopped.load(Ordering::Acquire));
        assert!(session.submit(PlaybackCommand::StopAll).is_err());
        assert!(session.stop().is_err());
    }
}
