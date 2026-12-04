use openwave_core::soundboard::*;
use std::sync::Arc;

#[test]
fn progress_tracks_trim_overlap_restart_loop_and_stop() {
    let clip = Arc::new(Clip::new("sound".into(), vec![[0.25; 2]; 100]).unwrap());
    let mut player = Player::default();
    let mut playback = Playback {
        mode: PlaybackMode::Overlap,
        start: 20,
        end: 80,
        fade_in: 0,
        fade_out: 0,
        gain: 1.0,
    };
    player.trigger(clip.clone(), playback).unwrap();
    player.render(&mut [[0.0; 2]; 10]).unwrap();
    player.trigger(clip.clone(), playback).unwrap();
    assert_eq!(
        player
            .progress()
            .iter()
            .map(|voice| voice.position)
            .collect::<Vec<_>>(),
        [30, 20]
    );
    assert!(
        player
            .progress()
            .iter()
            .all(|voice| voice.sound == "sound" && voice.start == 20 && voice.end == 80)
    );
    playback.mode = PlaybackMode::Restart;
    player.trigger(clip.clone(), playback).unwrap();
    assert_eq!(player.progress().len(), 1);
    assert_eq!(player.progress()[0].position, 20);
    player.render(&mut [[0.0; 2]; 60]).unwrap();
    assert!(player.progress().is_empty());
    playback.mode = PlaybackMode::Loop;
    player.trigger(clip, playback).unwrap();
    player.render(&mut [[0.0; 2]; 65]).unwrap();
    assert_eq!(player.progress()[0].position, 25);
    player.stop("sound");
    assert!(player.progress().is_empty());
}

#[derive(Debug)]
struct GeneratedPcm {
    failure: u8,
}
impl PcmSource for GeneratedPcm {
    fn frame_count(&self) -> usize {
        10_000_000
    }
    fn read_frames(
        &self,
        start: usize,
        output: &mut [[f32; 2]],
    ) -> openwave_core::model::Result<usize> {
        assert!(output.len() <= 256, "source reads must remain bounded");
        assert!(start + output.len() <= self.frame_count());
        if start >= 256 {
            match self.failure {
                1 => return Ok(output.len() - 1),
                2 => {
                    return Err(openwave_core::model::OperationError::unavailable(
                        "cache read failed",
                    ));
                }
                _ => {}
            }
        }
        for (index, frame) in output.iter_mut().enumerate() {
            let sample = match self.failure {
                3 if start + index >= 256 => f32::NAN,
                4 => f32::MAX,
                _ => ((start + index) % 32) as f32 / 16.0,
            };
            *frame = [sample, -sample];
        }
        Ok(output.len())
    }
}

#[test]
fn positional_sources_match_memory_for_trim_fades_loops_and_overlap() {
    for mode in [
        PlaybackMode::PlayStop,
        PlaybackMode::Restart,
        PlaybackMode::Overlap,
        PlaybackMode::Loop,
    ] {
        let streamed = Arc::new(
            Clip::from_source("sound".into(), Arc::new(GeneratedPcm { failure: 0 })).unwrap(),
        );
        let frames: Vec<_> = (0..1024)
            .map(|i| {
                let sample = (i % 32) as f32 / 16.0;
                [sample, -sample]
            })
            .collect();
        let memory = Arc::new(Clip::new("sound".into(), frames).unwrap());
        let p = Playback {
            mode,
            start: 17,
            end: 900,
            fade_in: 27,
            fade_out: 35,
            gain: 0.75,
        };
        let mut a = Player::default();
        let mut b = Player::default();
        for _ in 0..3 {
            a.trigger(streamed.clone(), p).unwrap();
            b.trigger(memory.clone(), p).unwrap();
            for count in [1, 257, 17, 1000] {
                let mut actual = vec![[0.0; 2]; count];
                let mut expected = actual.clone();
                a.render(&mut actual).unwrap();
                b.render(&mut expected).unwrap();
                assert_eq!(actual, expected, "{mode:?}");
                assert_eq!(a.active_voices(), b.active_voices());
                if count == 1 && mode != PlaybackMode::Loop {
                    // Retrigger while the first voice is still active.
                    a.trigger(streamed.clone(), p).unwrap();
                    b.trigger(memory.clone(), p).unwrap();
                }
            }
        }
    }
}

#[test]
fn source_failures_discard_partial_audio_and_stop_voices() {
    for failure in 1..=4 {
        let clip = Arc::new(
            Clip::from_source("fault".into(), Arc::new(GeneratedPcm { failure })).unwrap(),
        );
        let mut player = Player::default();
        let p = Playback {
            end: 512,
            ..play(PlaybackMode::Overlap)
        };
        player.trigger(clip.clone(), p).unwrap();
        if failure == 4 {
            player.trigger(clip, p).unwrap();
        }
        let mut output = [[9.0; 2]; 512];
        assert!(player.render(&mut output).is_err(), "failure {failure}");
        assert_eq!(output, [[0.0; 2]; 512]);
        assert_eq!(player.active_voices(), 0);
        player.render(&mut output).unwrap();
        assert_eq!(output, [[0.0; 2]; 512]);
    }
}
fn clip(id: &str) -> Arc<Clip> {
    Arc::new(Clip::new(id.into(), vec![[0.25, -0.5]; 8]).unwrap())
}
fn play(mode: PlaybackMode) -> Playback {
    Playback {
        mode,
        start: 0,
        end: 8,
        fade_in: 0,
        fade_out: 0,
        gain: 1.0,
    }
}

#[test]
fn retrigger_modes_and_cross_sound_policy_are_distinct() {
    let a = clip("a");
    let b = clip("b");
    let mut player = Player::default();
    player
        .trigger(a.clone(), play(PlaybackMode::PlayStop))
        .unwrap();
    player
        .trigger(a.clone(), play(PlaybackMode::PlayStop))
        .unwrap();
    assert_eq!(player.active_voices(), 0);
    player
        .trigger(a.clone(), play(PlaybackMode::Overlap))
        .unwrap();
    player
        .trigger(a.clone(), play(PlaybackMode::Overlap))
        .unwrap();
    let mut output = [[0.0; 2]; 1];
    player.render(&mut output).unwrap();
    assert_eq!(output, [[0.5, -1.0]]);
    player
        .trigger(b.clone(), play(PlaybackMode::Restart))
        .unwrap();
    assert_eq!(player.active_voices(), 1);
    player.set_multiple(true);
    player
        .trigger(a.clone(), play(PlaybackMode::Restart))
        .unwrap();
    assert_eq!(player.active_voices(), 2);
    player.trigger(a, play(PlaybackMode::Restart)).unwrap();
    assert_eq!(player.active_voices(), 2);
    player.stop("b");
    assert_eq!(player.active_voices(), 1);
    player.stop_all();
    assert_eq!(player.active_voices(), 0);
}

#[test]
fn trim_fades_loop_and_gain_render_exact_frame_boundaries() {
    let a = clip("a");
    let mut player = Player::default();
    player.set_gain(0.5).unwrap();
    let p = Playback {
        start: 2,
        end: 6,
        fade_in: 1,
        fade_out: 1,
        gain: 0.5,
        ..play(PlaybackMode::Loop)
    };
    player.trigger(a.clone(), p).unwrap();
    let mut output = [[9.0; 2]; 9];
    player.render(&mut output).unwrap();
    assert_eq!(
        output,
        [
            [0.0, 0.0],
            [0.0625, -0.125],
            [0.0625, -0.125],
            [0.0, 0.0],
            [0.0, 0.0],
            [0.0625, -0.125],
            [0.0625, -0.125],
            [0.0, 0.0],
            [0.0, 0.0]
        ]
    );
    player.trigger(a, p).unwrap();
    player.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 9]);
}

#[test]
fn invalid_edits_and_overlap_exhaustion_preserve_active_audio() {
    let a = clip("a");
    let mut player = Player::default();
    for _ in 0..MAX_VOICES {
        player
            .trigger(a.clone(), play(PlaybackMode::Overlap))
            .unwrap();
    }
    assert!(
        player
            .trigger(a.clone(), play(PlaybackMode::Overlap))
            .is_err()
    );
    assert!(
        player
            .trigger(
                a.clone(),
                Playback {
                    end: 99,
                    ..play(PlaybackMode::Restart)
                }
            )
            .is_err()
    );
    assert!(player.set_gain(f32::NAN).is_err());
    assert_eq!(player.active_voices(), MAX_VOICES);
    assert!(Clip::new("bad".into(), vec![[f32::NAN, 0.0]]).is_err());
    let mut output = [[0.0; 2]; 9];
    player.render(&mut output).unwrap();
    assert_eq!(output[0], [16.0, -32.0]);
    assert_eq!(output[8], [0.0; 2]);
    assert_eq!(player.active_voices(), 0);
}

#[test]
fn rendering_is_independent_of_callback_block_size() {
    let a = clip("a");
    let p = Playback {
        fade_in: 2,
        fade_out: 3,
        ..play(PlaybackMode::Loop)
    };
    let mut whole = Player::default();
    let mut split = Player::default();
    whole.trigger(a.clone(), p).unwrap();
    split.trigger(a, p).unwrap();
    let mut expected = [[0.0; 2]; 23];
    whole.render(&mut expected).unwrap();
    let mut actual = [[0.0; 2]; 23];
    for chunk in actual.chunks_mut(3) {
        split.render(chunk).unwrap();
    }
    assert_eq!(actual, expected);
}

#[test]
fn restart_rewinds_and_trim_excludes_outside_frames() {
    let a = Arc::new(
        Clip::new(
            "ramp".into(),
            vec![[0.9; 2], [0.1; 2], [0.2; 2], [0.3; 2], [0.8; 2]],
        )
        .unwrap(),
    );
    let p = Playback {
        start: 1,
        end: 4,
        ..play(PlaybackMode::Restart)
    };
    let mut player = Player::default();
    player.trigger(a.clone(), p).unwrap();
    let mut first = [[0.0; 2]; 2];
    player.render(&mut first).unwrap();
    assert_eq!(first, [[0.1; 2], [0.2; 2]]);
    player.trigger(a, p).unwrap();
    let mut restarted = [[0.0; 2]; 4];
    player.render(&mut restarted).unwrap();
    assert_eq!(restarted, [[0.1; 2], [0.2; 2], [0.3; 2], [0.0; 2]]);
    assert!(Clip::new("overflow".into(), vec![[f32::MAX; 2]]).is_err());
}

#[test]
fn category_shuffle_exhausts_each_cycle_without_boundary_repeats() {
    let members = vec!["a".into(), "b".into(), "c".into()];
    let mut bag = ShuffleBag::default();
    let mut previous = None;
    for _ in 0..10 {
        let mut cycle = std::collections::BTreeSet::new();
        for _ in 0..3 {
            let next = bag.next(&members, |count| count - 1).unwrap().unwrap();
            assert_ne!(previous.as_ref(), Some(&next));
            assert!(cycle.insert(next.clone()));
            previous = Some(next);
        }
        assert_eq!(cycle.len(), 3);
    }
}

#[test]
fn shuffle_handles_category_edits_empty_and_single_sound() {
    let mut bag = ShuffleBag::default();
    assert_eq!(
        bag.next(&["a".into(), "b".into()], |_| 0)
            .unwrap()
            .as_deref(),
        Some("a")
    );
    // a was already played, b was removed, and new c must join this cycle.
    assert_eq!(
        bag.next(&["c".into(), "a".into()], |_| 0)
            .unwrap()
            .as_deref(),
        Some("c")
    );
    assert_eq!(
        bag.next(&["a".into(), "c".into()], |_| 0)
            .unwrap()
            .as_deref(),
        Some("a")
    );
    let before = bag.clone();
    assert!(bag.next(&["a".into(), "c".into()], |count| count).is_err());
    assert_eq!(bag, before);
    assert!(bag.next(&["a".into(), "a".into()], |_| 0).is_err());
    assert_eq!(bag, before);
    assert_eq!(
        bag.next(&[], |_| panic!("empty category draws no randomness"))
            .unwrap(),
        None
    );
    for _ in 0..3 {
        assert_eq!(
            bag.next(&["only".into()], |_| 0).unwrap().as_deref(),
            Some("only")
        );
    }
}
