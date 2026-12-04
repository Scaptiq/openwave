//! Serialized soundboard control and disk reads outside the UI/audio callback.
use openwave_core::{
    model::{ErrorCode, OperationError, Result},
    soundboard::{Clip, Playback, Player},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// A fixed 10 ms render request prevents a caller from allocating arbitrary
/// audio blocks or loading an entire sound through the worker queue.
pub const BLOCK_FRAMES: usize = 480;
const QUEUE_CAPACITY: usize = 32;

pub enum PlaybackCommand {
    Configure {
        gain: f32,
        multiple: bool,
    },
    TriggerConfigured {
        clip: Arc<Clip>,
        playback: Playback,
        gain: f32,
        multiple: bool,
    },
    Trigger {
        clip: Arc<Clip>,
        playback: Playback,
    },
    Stop(String),
    StopAll,
    SetMultiple(bool),
    SetGain(f32),
    Render,
}
pub enum PlaybackReply {
    Applied {
        active_voices: usize,
    },
    Audio {
        frames: Box<[[f32; 2]; BLOCK_FRAMES]>,
        active_voices: usize,
        progress: Vec<openwave_core::soundboard::VoiceProgress>,
    },
}
struct Request {
    command: PlaybackCommand,
    reply: SyncSender<Result<PlaybackReply>>,
}

/// One owner, one ordered bounded queue. Submission never waits for disk IO.
/// The transport requests the next block only after consuming the previous one;
/// it must not submit blocks speculatively, which would add control latency.
pub struct PlaybackWorker {
    commands: SyncSender<Request>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl PlaybackWorker {
    pub fn spawn() -> Result<Self> {
        let (commands, requests) = mpsc::sync_channel::<Request>(QUEUE_CAPACITY);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopping = cancel.clone();
        let thread = thread::Builder::new()
            .name("openwave-soundboard".into())
            .spawn(move || {
                let mut player = Player::default();
                while !stopping.load(Ordering::Acquire) {
                    match requests.recv_timeout(Duration::from_millis(10)) {
                        Ok(request) => {
                            if stopping.load(Ordering::Acquire) {
                                let _ = request.reply.send(Err(cancelled()));
                                break;
                            }
                            let result = execute(&mut player, request.command);
                            let _ = request.reply.send(if stopping.load(Ordering::Acquire) {
                                Err(cancelled())
                            } else {
                                result
                            });
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                player.stop_all();
                // Every accepted queued operation receives a terminal result.
                while let Ok(request) = requests.try_recv() {
                    let _ = request.reply.send(Err(cancelled()));
                }
            })?;
        Ok(Self {
            commands,
            cancel,
            thread: Some(thread),
        })
    }

    /// Dropping the reply does not cancel an accepted command. Never retry a
    /// trigger merely because its acknowledgement has not arrived yet.
    pub fn submit(&self, command: PlaybackCommand) -> Result<Receiver<Result<PlaybackReply>>> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .try_send(Request { command, reply })
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    OperationError::new(ErrorCode::Busy, "Soundboard command queue is full")
                }
                TrySendError::Disconnected(_) => {
                    OperationError::unavailable("Soundboard worker stopped")
                }
            })?;
        Ok(result)
    }

    /// Stop admission immediately; finish the current local-file read before
    /// joining. This is worker teardown, not a hard deadline on filesystem IO.
    pub fn shutdown(&mut self) -> Result<()> {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| OperationError::unavailable("Soundboard worker panicked"))?;
        }
        Ok(())
    }
}
impl Drop for PlaybackWorker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
fn cancelled() -> OperationError {
    OperationError::new(ErrorCode::Cancelled, "Soundboard worker is stopping")
}
fn execute(player: &mut Player, command: PlaybackCommand) -> Result<PlaybackReply> {
    match command {
        PlaybackCommand::Configure { gain, multiple } => {
            player.set_gain(gain)?;
            player.set_multiple(multiple);
        }
        PlaybackCommand::TriggerConfigured {
            clip,
            playback,
            gain,
            multiple,
        } => {
            playback.validate_frames(clip.frame_count())?;
            player.set_gain(gain)?;
            player.set_multiple(multiple);
            player.trigger(clip, playback)?;
        }
        PlaybackCommand::Trigger { clip, playback } => player.trigger(clip, playback)?,
        PlaybackCommand::Stop(id) => player.stop(&id),
        PlaybackCommand::StopAll => player.stop_all(),
        PlaybackCommand::SetMultiple(enabled) => player.set_multiple(enabled),
        PlaybackCommand::SetGain(gain) => player.set_gain(gain)?,
        PlaybackCommand::Render => {
            let mut frames = Box::new([[0.0; 2]; BLOCK_FRAMES]);
            player.render(&mut frames[..])?;
            return Ok(PlaybackReply::Audio {
                frames,
                active_voices: player.active_voices(),
                progress: player.progress(),
            });
        }
    }
    Ok(PlaybackReply::Applied {
        active_voices: player.active_voices(),
    })
}
