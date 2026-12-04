use openwave_core::{
    model::{ErrorCode, OperationError, Result},
    soundboard::{Clip, PcmSource, Playback, PlaybackMode},
};
use openwave_runtime::soundboard::{
    PlaybackCommand as Command, PlaybackReply as Reply, PlaybackWorker,
};
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

fn playback() -> Playback {
    Playback {
        mode: PlaybackMode::Overlap,
        start: 0,
        end: 2000,
        fade_in: 0,
        fade_out: 0,
        gain: 1.0,
    }
}
fn receive(reply: mpsc::Receiver<Result<Reply>>) -> Result<Reply> {
    reply.recv_timeout(Duration::from_secs(3)).unwrap()
}
fn audio(reply: Reply) -> (Box<[[f32; 2]; 480]>, usize) {
    match reply {
        Reply::Audio {
            frames,
            active_voices,
            ..
        } => (frames, active_voices),
        _ => panic!("expected audio response"),
    }
}

#[test]
fn render_reports_positions_for_the_returned_audio_block() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    receive(
        worker
            .submit(Command::Trigger {
                clip: Arc::new(Clip::new("progress".into(), vec![[0.25; 2]; 2000]).unwrap()),
                playback: playback(),
            })
            .unwrap(),
    )
    .unwrap();
    let Reply::Audio {
        progress,
        active_voices,
        frames,
    } = receive(worker.submit(Command::Render).unwrap()).unwrap()
    else {
        panic!("expected audio")
    };
    assert_eq!(active_voices, 1);
    assert_eq!(frames[479], [0.25; 2]);
    assert_eq!(progress.len(), 1);
    assert_eq!(progress[0].sound, "progress");
    assert_eq!(progress[0].position, 480);
    assert_eq!((progress[0].start, progress[0].end), (0, 2000));
    receive(worker.submit(Command::StopAll).unwrap()).unwrap();
    let Reply::Audio { progress, .. } = receive(worker.submit(Command::Render).unwrap()).unwrap()
    else {
        panic!("expected audio")
    };
    assert!(progress.is_empty());
    worker.shutdown().unwrap();
}

#[test]
fn stopping_one_sound_removes_its_overlaps_without_restarting_other_voices() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    for name in ["overlap", "overlap", "remaining"] {
        let samples = if name == "remaining" {
            (0..2000).map(|i| [i as f32 / 2000.0; 2]).collect()
        } else {
            vec![[0.125; 2]; 2000]
        };
        receive(
            worker
                .submit(Command::TriggerConfigured {
                    clip: Arc::new(Clip::new(name.into(), samples).unwrap()),
                    playback: playback(),
                    gain: 1.0,
                    multiple: true,
                })
                .unwrap(),
        )
        .unwrap();
    }
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 3);
    assert_eq!(frames[0], [0.25; 2]);
    let stopped = receive(worker.submit(Command::Stop("overlap".into())).unwrap()).unwrap();
    assert!(matches!(stopped, Reply::Applied { active_voices: 1 }));
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 1);
    assert_eq!(frames[0], [480.0 / 2000.0; 2]);
    assert_eq!(frames[479], [959.0 / 2000.0; 2]);
    receive(worker.submit(Command::Stop("missing".into())).unwrap()).unwrap();
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 1);
    assert_eq!(frames[0], [960.0 / 2000.0; 2]);
    worker.shutdown().unwrap();
}

#[test]
fn live_configuration_changes_gain_without_restarting_active_audio() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    let samples: Vec<_> = (0..2000).map(|i| [i as f32 / 2000.0; 2]).collect();
    receive(
        worker
            .submit(Command::Trigger {
                clip: Arc::new(Clip::new("ramp".into(), samples).unwrap()),
                playback: playback(),
            })
            .unwrap(),
    )
    .unwrap();
    let (_, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 1);
    receive(
        worker
            .submit(Command::Configure {
                gain: 0.5,
                multiple: true,
            })
            .unwrap(),
    )
    .unwrap();
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 1);
    assert_eq!(frames[0], [480.0 / 2000.0 * 0.5; 2]);
    assert_eq!(frames[479], [959.0 / 2000.0 * 0.5; 2]);
    assert!(
        receive(
            worker
                .submit(Command::Configure {
                    gain: f32::NAN,
                    multiple: false
                })
                .unwrap()
        )
        .is_err()
    );
    receive(
        worker
            .submit(Command::Trigger {
                clip: Arc::new(Clip::new("second".into(), vec![[0.0; 2]; 2000]).unwrap()),
                playback: playback(),
            })
            .unwrap(),
    )
    .unwrap();
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(
        voices, 2,
        "invalid gain must not change the simultaneous-playback policy"
    );
    assert_eq!(frames[0], [960.0 / 2000.0 * 0.5; 2]);
    worker.shutdown().unwrap();
}

#[test]
fn configured_trigger_applies_library_gain_and_cross_sound_policy_together() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    for (name, multiple) in [("first", false), ("second", true)] {
        receive(
            worker
                .submit(Command::TriggerConfigured {
                    clip: Arc::new(Clip::new(name.into(), vec![[0.25, -0.5]; 2000]).unwrap()),
                    playback: playback(),
                    gain: 0.5,
                    multiple,
                })
                .unwrap(),
        )
        .unwrap();
    }
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 2);
    assert!(frames.iter().all(|frame| *frame == [0.25, -0.5]));
    receive(
        worker
            .submit(Command::TriggerConfigured {
                clip: Arc::new(Clip::new("third".into(), vec![[0.25, -0.5]; 2000]).unwrap()),
                playback: playback(),
                gain: 0.25,
                multiple: false,
            })
            .unwrap(),
    )
    .unwrap();
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 1);
    assert!(frames.iter().all(|frame| *frame == [0.0625, -0.125]));
    worker.shutdown().unwrap();
}

#[test]
fn ordered_controls_render_exactly_once_even_when_a_reply_is_dropped() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    let clip = Arc::new(Clip::new("clip".into(), vec![[0.25, -0.5]; 2000]).unwrap());
    drop(
        worker
            .submit(Command::Trigger {
                clip: clip.clone(),
                playback: playback(),
            })
            .unwrap(),
    );
    let triggered = worker
        .submit(Command::Trigger {
            clip,
            playback: playback(),
        })
        .unwrap();
    let rendered = worker.submit(Command::Render).unwrap();
    assert!(matches!(
        receive(triggered).unwrap(),
        Reply::Applied { active_voices: 2 }
    ));
    let (frames, voices) = audio(receive(rendered).unwrap());
    assert_eq!(voices, 2);
    assert!(frames.iter().all(|frame| *frame == [0.5, -1.0]));
    assert!(receive(worker.submit(Command::SetGain(f32::NAN)).unwrap()).is_err());
    let (frames, _) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(frames[0], [0.5, -1.0]);
    receive(worker.submit(Command::StopAll).unwrap()).unwrap();
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 0);
    assert!(frames.iter().all(|frame| *frame == [0.0; 2]));
    worker.shutdown().unwrap();
    assert!(worker.submit(Command::Render).is_err());
}

#[derive(Debug)]
struct SlowPcm {
    started: mpsc::SyncSender<std::thread::ThreadId>,
    release: Mutex<mpsc::Receiver<()>>,
}
impl PcmSource for SlowPcm {
    fn frame_count(&self) -> usize {
        2000
    }
    fn read_frames(&self, _: usize, _: &mut [[f32; 2]]) -> Result<usize> {
        self.started.send(std::thread::current().id()).unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        Err(OperationError::unavailable("fixture disk failure"))
    }
}

#[test]
fn disk_read_is_off_caller_thread_and_backpressure_does_not_block_control_admission() {
    let mut worker = PlaybackWorker::spawn().unwrap();
    let (started, reading) = mpsc::sync_channel(1);
    let (release, resumed) = mpsc::sync_channel(1);
    let clip = Arc::new(
        Clip::from_source(
            "slow".into(),
            Arc::new(SlowPcm {
                started,
                release: Mutex::new(resumed),
            }),
        )
        .unwrap(),
    );
    receive(
        worker
            .submit(Command::Trigger {
                clip,
                playback: playback(),
            })
            .unwrap(),
    )
    .unwrap();
    let block = worker.submit(Command::Render).unwrap();
    let reader = reading.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_ne!(reader, std::thread::current().id());
    let queued: Vec<_> = (0..32)
        .map(|_| worker.submit(Command::StopAll).unwrap())
        .collect();
    let error = match worker.submit(Command::Render) {
        Err(error) => error,
        Ok(_) => panic!("unbounded queue"),
    };
    assert_eq!(error.code, ErrorCode::Busy);
    release.send(()).unwrap();
    assert!(receive(block).is_err());
    for reply in queued {
        assert!(matches!(
            receive(reply).unwrap(),
            Reply::Applied { active_voices: 0 }
        ));
    }
    let (frames, voices) = audio(receive(worker.submit(Command::Render).unwrap()).unwrap());
    assert_eq!(voices, 0);
    assert!(frames.iter().all(|frame| *frame == [0.0; 2]));
    worker.shutdown().unwrap();
}
