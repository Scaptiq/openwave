use openwave_runtime::{
    process::CommandRunner,
    soundboard::{DecodeBudget, decode_media, stage_media},
};
use std::{fs, path::Path, sync::atomic::AtomicBool, time::Duration};

fn wav(path: &Path) {
    let frames = 4800u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + frames * 4).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&48000u32.to_le_bytes());
    bytes.extend_from_slice(&192000u32.to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(frames * 4).to_le_bytes());
    for frame in 0..frames {
        let value = if frame % 48 < 24 { 8192i16 } else { -8192 };
        bytes.extend_from_slice(&value.to_le_bytes());
        bytes.extend_from_slice(&(-value * 2).to_le_bytes());
    }
    fs::write(path, bytes).unwrap();
}
fn budget(bytes: u64) -> DecodeBudget {
    DecodeBudget {
        bytes,
        timeout: Duration::from_secs(10),
    }
}

#[test]
fn one_millisecond_float_wav_decodes_exactly_at_cache_limit() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("tone.wav");
    let assets = root.path().join("assets");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    let frames: Vec<[f32; 2]> = (0..48)
        .map(|i| {
            let sample = (0.25 * (std::f64::consts::TAU * i as f64 / 48.0).sin()) as f32;
            [sample; 2]
        })
        .collect();
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36u32 + 48 * 8).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&3u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&384000u32.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(&32u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(48u32 * 8).to_le_bytes());
    for sample in frames.iter().flatten() {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(&source, wav).unwrap();
    let asset = stage_media(&source, &assets).unwrap();
    fs::remove_file(source).unwrap();
    let decoded = decode_media(
        &assets,
        &asset,
        &cache,
        budget(48 * 8),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(decoded.frame_count(), 48);
    let mut actual = [[0.0; 2]; 48];
    assert_eq!(decoded.read_frames(0, &mut actual).unwrap(), 48);
    assert_eq!(actual.as_slice(), frames.as_slice());
    drop(decoded);
    assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
}

#[test]
fn imported_library_survives_restart_and_failed_import_does_not_change_metadata() {
    use openwave_runtime::soundboard::LibraryStore;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("selected.wav");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    let mut store = LibraryStore::open(root.path()).unwrap();
    let active = AtomicBool::new(false);
    fs::write(&source, b"not audio").unwrap();
    assert!(
        store
            .import(
                &source,
                "Invalid".into(),
                None,
                &cache,
                budget(100000),
                &active
            )
            .is_err()
    );
    assert!(store.current().sounds.is_empty());
    assert!(!root.path().join("soundboard.json").exists());
    wav(&source);
    let clip = store
        .import(
            &source,
            "My sound".into(),
            None,
            &cache,
            budget(100000),
            &active,
        )
        .unwrap();
    let id = clip.id().to_owned();
    assert_eq!(clip.frame_count(), 4800);
    drop(clip);
    fs::remove_file(&source).unwrap();
    let mut metadata = store.current().clone();
    metadata.sounds[0].playback.start = 24;
    metadata.sounds[0].playback.end = 96;
    metadata.sounds[0].name = "Renamed".into();
    store.save_metadata(metadata.clone()).unwrap();
    let mut forged = metadata.clone();
    forged.sounds[0].frames += 1;
    assert!(store.save_metadata(forged).is_err());
    drop(store);
    let mut reopened = LibraryStore::open(root.path()).unwrap();
    assert_eq!(reopened.current(), &metadata);
    let clip = reopened
        .load_clip(&id, &cache, budget(100000), &active)
        .unwrap();
    let mut player = openwave_core::soundboard::Player::default();
    player.trigger(clip, metadata.sounds[0].playback).unwrap();
    let mut frames = [[0.0; 2]; 73];
    player.render(&mut frames).unwrap();
    assert_eq!(frames[0], [-0.25, 0.5]);
    assert_eq!(frames[72], [0.0; 2]);
    let before = fs::read(root.path().join("soundboard.json")).unwrap();
    assert!(
        reopened
            .import(
                &source,
                "Cancelled".into(),
                None,
                &cache,
                budget(100000),
                &AtomicBool::new(true)
            )
            .is_err()
    );
    fs::write(
        root.path()
            .join("soundboard-assets")
            .join(&metadata.sounds[0].asset),
        b"corrupt",
    )
    .unwrap();
    assert!(
        reopened
            .load_clip(&id, &cache, budget(100000), &active)
            .is_err()
    );
    assert_eq!(
        fs::read(root.path().join("soundboard.json")).unwrap(),
        before
    );
    assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
}

#[test]
fn background_playback_uses_current_edits_and_rejects_removed_or_cancelled_sounds() {
    use openwave_core::soundboard::Player;
    use openwave_runtime::soundboard::LibraryStore;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("selected.wav");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    wav(&source);
    let active = AtomicBool::new(false);
    let mut store = LibraryStore::open(root.path()).unwrap();
    let clip = store
        .import(
            &source,
            "Sound".into(),
            None,
            &cache,
            budget(100000),
            &active,
        )
        .unwrap();
    let id = clip.id().to_owned();
    drop(clip);
    fs::remove_file(source).unwrap();
    let plan = store.plan_playback(&id).unwrap();
    let directory = cache.clone();
    let worker = std::thread::spawn(move || {
        plan.prepare(&directory, budget(100000), &AtomicBool::new(false))
    });
    let mut edited = store.current().clone();
    edited.sounds[0].playback.start = 24;
    edited.sounds[0].playback.end = 25;
    edited.sounds[0].playback.gain = 0.5;
    store.save_metadata(edited).unwrap();
    let prepared = worker.join().unwrap().unwrap();
    let (clip, playback) = store.resolve_playback(prepared, &active).unwrap();
    let mut player = Player::default();
    player.trigger(clip, playback).unwrap();
    let mut samples = [[0.0; 2]; 2];
    player.render(&mut samples).unwrap();
    assert_eq!(samples, [[-0.125, 0.25], [0.0, 0.0]]);
    drop(player);

    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare(&cache, budget(100000), &active)
        .unwrap();
    assert!(
        store
            .resolve_playback(prepared, &AtomicBool::new(true))
            .is_err()
    );
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);

    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare(&cache, budget(100000), &active)
        .unwrap();
    let mut removed = store.current().clone();
    removed.sounds.clear();
    store.save_metadata(removed).unwrap();
    assert!(store.resolve_playback(prepared, &active).is_err());
    assert!(store.plan_playback(&id).is_err());
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);

    // Undo removal restores the validated identity and current trim. The
    // selected original has already been deleted; only managed media remains.
    store.undo().unwrap();
    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare(&cache, budget(100000), &active)
        .unwrap();
    let (clip, playback) = store.resolve_playback(prepared, &active).unwrap();
    let mut player = Player::default();
    player.trigger(clip, playback).unwrap();
    player.render(&mut samples).unwrap();
    assert_eq!(samples, [[-0.125, 0.25], [0.0, 0.0]]);
    drop(player);
    store.undo().unwrap(); // trim edit
    store.undo().unwrap(); // import
    assert!(store.current().sounds.is_empty());
    assert!(store.plan_playback(&id).is_err());
    store.redo().unwrap();
    assert_eq!(store.current().sounds[0].id, id);
    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare(&cache, budget(100000), &active)
        .unwrap();
    drop(store.resolve_playback(prepared, &active).unwrap());
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
}

#[test]
fn waveform_analysis_uses_managed_media_rechecks_identity_and_releases_cache() {
    use openwave_core::soundboard::WaveformPeak;
    use openwave_runtime::soundboard::LibraryStore;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("selected.wav");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    wav(&source);
    let active = AtomicBool::new(false);
    let mut store = LibraryStore::open(root.path()).unwrap();
    let clip = store
        .import(
            &source,
            "Sound".into(),
            None,
            &cache,
            budget(100000),
            &active,
        )
        .unwrap();
    let id = clip.id().to_owned();
    drop(clip);
    fs::remove_file(source).unwrap();
    let before = fs::read(root.path().join("soundboard.json")).unwrap();
    let plan = store.plan_playback(&id).unwrap();
    let directory = cache.clone();
    let worker = std::thread::spawn(move || {
        plan.prepare_waveform(&directory, budget(100000), 100, &AtomicBool::new(false))
    });
    let prepared = worker.join().unwrap().unwrap();
    assert_eq!(
        fs::read(root.path().join("soundboard.json")).unwrap(),
        before
    );
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    let mut edited = store.current().clone();
    edited.sounds[0].playback.start = 24;
    edited.sounds[0].playback.end = 25;
    store.save_metadata(edited).unwrap();
    let waveform = store.resolve_waveform(prepared, &active).unwrap();
    assert_eq!(waveform.frames, 4800);
    assert_eq!(
        waveform.peaks,
        vec![
            WaveformPeak {
                min: -0.5,
                max: 0.5
            };
            100
        ]
    );
    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare_waveform(&cache, budget(100000), 100, &active)
        .unwrap();
    assert!(
        store
            .resolve_waveform(prepared, &AtomicBool::new(true))
            .is_err()
    );
    let prepared = store
        .plan_playback(&id)
        .unwrap()
        .prepare_waveform(&cache, budget(100000), 100, &active)
        .unwrap();
    let mut removed = store.current().clone();
    removed.sounds.clear();
    store.save_metadata(removed).unwrap();
    assert!(store.resolve_waveform(prepared, &active).is_err());
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
}

#[test]
fn background_preparation_preserves_intervening_edits_and_rechecks_commit() {
    use openwave_core::soundboard::library::Category;
    use openwave_runtime::soundboard::LibraryStore;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("selected.wav");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    wav(&source);
    let mut store = LibraryStore::open(root.path()).unwrap();
    let plan = store.plan_import("Background".into(), None).unwrap();
    let worker_source = source.clone();
    let worker_cache = cache.clone();
    let worker = std::thread::spawn(move || {
        plan.prepare(
            &worker_source,
            &worker_cache,
            budget(100000),
            &AtomicBool::new(false),
        )
    });
    let mut edited = store.current().clone();
    edited.gain = 0.3;
    edited.multiple = true;
    store.save_metadata(edited.clone()).unwrap();
    let prepared = worker.join().unwrap().unwrap();
    assert_eq!(
        store.current(),
        &edited,
        "preparation must not publish metadata"
    );
    let active = AtomicBool::new(false);
    drop(store.commit_import(prepared, &active).unwrap());
    assert_eq!(store.current().gain, 0.3);
    assert!(store.current().multiple);
    assert_eq!(store.current().sounds.len(), 1);

    let prepared = store
        .plan_import("Cancelled".into(), None)
        .unwrap()
        .prepare(&source, &cache, budget(100000), &active)
        .unwrap();
    let before = fs::read(root.path().join("soundboard.json")).unwrap();
    assert!(
        store
            .commit_import(prepared, &AtomicBool::new(true))
            .is_err()
    );
    assert_eq!(
        fs::read(root.path().join("soundboard.json")).unwrap(),
        before
    );

    let mut categories = store.current().clone();
    categories.categories.push(Category {
        id: "removed".into(),
        name: "Removed".into(),
    });
    store.save_metadata(categories).unwrap();
    let prepared = store
        .plan_import("Late".into(), Some("removed".into()))
        .unwrap()
        .prepare(&source, &cache, budget(100000), &active)
        .unwrap();
    let mut edited = store.current().clone();
    edited.remove_category("removed");
    store.save_metadata(edited.clone()).unwrap();
    assert!(store.commit_import(prepared, &active).is_err());
    assert_eq!(store.current(), &edited);
    assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
}

#[test]
fn seven_import_formats_decode_from_managed_blobs_without_audio_devices() {
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("original.wav");
    let assets = root.path().join("assets");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    wav(&original);
    for (extension, codec) in [
        ("wav", "pcm_s16le"),
        ("mp3", "libmp3lame"),
        ("ogg", "vorbis"),
        ("m4a", "aac"),
        ("aac", "aac"),
        ("flac", "flac"),
        ("wma", "wmav2"),
    ] {
        let source = root.path().join(format!("sound.{extension}"));
        let args: Vec<String> = [
            "-nostdin",
            "-v",
            "error",
            "-i",
            original.to_str().unwrap(),
            "-c:a",
            codec,
            "-strict",
            "-2",
            source.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        CommandRunner::default()
            .run("ffmpeg", &args, Duration::from_secs(10))
            .unwrap();
        let asset = stage_media(&source, &assets).unwrap();
        // The decoder must use the managed blob, not retain the selected path.
        fs::remove_file(source).unwrap();
        let media = decode_media(
            &assets,
            &asset,
            &cache,
            budget(1_000_000),
            &AtomicBool::new(false),
        )
        .unwrap_or_else(|error| panic!("{extension}: {error}"));
        assert!(
            (4000..=8192).contains(&media.frame_count()),
            "{extension}: {}",
            media.frame_count()
        );
        let mut frames = [[0.0; 2]; 4800];
        let count = media.read_frames(0, &mut frames).unwrap();
        assert!(
            frames[..count].iter().any(|frame| frame[0].abs() > 0.1),
            "{extension}"
        );
        if extension == "wav" || extension == "flac" {
            assert_eq!(media.frame_count(), 4800);
            assert_eq!(frames[0], [0.25, -0.5]);
            assert_eq!(frames[24], [-0.25, 0.5]);
            let mut tail = [[9.0; 2]; 4];
            assert_eq!(media.read_frames(4799, &mut tail).unwrap(), 1);
            assert_eq!(tail[1..], [[0.0; 2]; 3]);
            assert_eq!(media.read_frames(0, &mut tail).unwrap(), 4);
            assert_eq!(tail[0], [0.25, -0.5]);
        }
        let clip = std::sync::Arc::new(media.into_clip(extension.into()).unwrap());
        let mut player = openwave_core::soundboard::Player::default();
        let playback = openwave_core::soundboard::Playback {
            mode: openwave_core::soundboard::PlaybackMode::Loop,
            start: 0,
            end: clip.frame_count(),
            fade_in: 0,
            fade_out: 0,
            gain: 1.0,
        };
        player.trigger(clip, playback).unwrap();
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
        let mut rendered = [[0.0; 2]; 9000];
        player.render(&mut rendered).unwrap();
        assert!(rendered.iter().any(|frame| frame[0].abs() > 0.1));
        assert_eq!(player.active_voices(), 1);
        drop(player);
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    }
}

#[test]
fn budget_cancellation_corruption_and_invalid_audio_do_not_publish_partial_sounds() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("sound.wav");
    let assets = root.path().join("assets");
    let cache = root.path().join("cache");
    fs::create_dir(&cache).unwrap();
    wav(&source);
    let asset = stage_media(&source, &assets).unwrap();
    let cancelled = AtomicBool::new(true);
    assert!(decode_media(&assets, &asset, &cache, budget(38400), &cancelled).is_err());
    let active = AtomicBool::new(false);
    assert!(decode_media(&assets, &asset, &cache, budget(38399), &active).is_err());
    let media = decode_media(&assets, &asset, &cache, budget(38400), &active).unwrap();
    assert_eq!(media.frame_count(), 4800);
    drop(media);
    fs::write(assets.join(&asset.id), b"corrupt").unwrap();
    assert!(decode_media(&assets, &asset, &cache, budget(38400), &active).is_err());
    fs::write(&source, b"this is not WAV audio").unwrap();
    let invalid = stage_media(&source, &assets).unwrap();
    assert!(decode_media(&assets, &invalid, &cache, budget(38400), &active).is_err());
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
}
