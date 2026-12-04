use openwave_core::soundboard::*;
use std::sync::Arc;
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
    player.render(&mut output);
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
    player.render(&mut output);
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
    player.render(&mut output);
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
    player.render(&mut output);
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
    whole.render(&mut expected);
    let mut actual = [[0.0; 2]; 23];
    for chunk in actual.chunks_mut(3) {
        split.render(chunk);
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
    player.render(&mut first);
    assert_eq!(first, [[0.1; 2], [0.2; 2]]);
    player.trigger(a, p).unwrap();
    let mut restarted = [[0.0; 2]; 4];
    player.render(&mut restarted);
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
