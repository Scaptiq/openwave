use openwave_core::backup::{CONFIG_FILES, ConfigurationBackup, RestoreAction};
use serde_json::json;

fn backup() -> ConfigurationBackup {
    ConfigurationBackup {
        schema: 1,
        soundboard: None,
        application_version: "test-build".into(),
        created_unix_seconds: 123,
        files: CONFIG_FILES
            .into_iter()
            .map(|name| (name.into(), None))
            .collect(),
    }
}
#[test]
fn full_archive_preserves_absence_extensions_and_routing_preferences() {
    let mut original = backup();
    original.files.insert(
        "sources.json".into(),
        Some(json!({"music":{
            "kind":"app","name":"Music","custom":{"opaque":[0,128,255]},"match_app_names":["Player"]
        }})),
    );
    original.files.insert("mixes.json".into(), Some(json!({
        "outputs":{"personal":["headphones","speakers"]},"extension":{"future":true},
        "smart_switch":{"enabled":true,"listening_mix":"personal","priority":["headphones","speakers"]}
    })));
    original.files.insert(
        "ui-state.json".into(),
        Some(json!({"offered_capture_nodes":["removed-input"]})),
    );
    assert_eq!(
        ConfigurationBackup::decode(&original.encode().unwrap()).unwrap(),
        original
    );
    assert_eq!(original.files["scenes.json"], None);
}
#[test]
fn incomplete_foreign_or_invalid_archives_are_rejected_without_path_interpretation() {
    let mut value = backup();
    value.files.remove("sources.json");
    assert!(value.encode().is_err());
    value.files.insert("../sources.json".into(), None);
    assert!(value.encode().is_err());
    let mut value = backup();
    value.schema = 2;
    assert!(value.encode().is_err());
    let mut value = backup();
    value.files.insert(
        "mixes.json".into(),
        Some(json!({"outputs":{"personal":["auto","speakers"]}})),
    );
    assert!(value.encode().is_err());
    assert!(ConfigurationBackup::decode(b"{}").is_err());
}

#[test]
fn restore_preview_reports_each_file_action_and_effective_counts() {
    let mut current = backup();
    current
        .files
        .insert("ui-state.json".into(), Some(json!({})));
    current.files.insert(
        "mixes.json".into(),
        Some(json!({"outputs":{"personal":"headphones"}})),
    );
    let mut target = backup();
    target.files.insert(
        "sources.json".into(),
        Some(json!({
            "music":{"kind":"app","name":"Music","match_app_names":["Player"]}
        })),
    );
    target.files.insert(
        "mixes.json".into(),
        Some(json!({"outputs":{"personal":"speakers"}})),
    );
    let original_current = current.clone();
    let original_target = target.clone();
    let preview = target.preview_against(&current).unwrap();
    assert_eq!(
        preview
            .files
            .iter()
            .map(|change| (change.name, change.action))
            .collect::<Vec<_>>(),
        vec![
            ("sources.json", RestoreAction::Create),
            ("mixdefs.json", RestoreAction::Unchanged),
            ("mixes.json", RestoreAction::Replace),
            ("ui-state.json", RestoreAction::Remove),
            ("scenes.json", RestoreAction::Unchanged),
        ]
    );
    assert_eq!(preview.before.sources, 0);
    assert_eq!(preview.after.sources, 1);
    assert_eq!(
        preview.after.mixes,
        openwave_core::model::default_mixes().len()
    );
    assert_eq!(preview.after.scenes, 0);
    assert_eq!(preview.after.plugins, 0);
    assert_eq!(current, original_current);
    assert_eq!(target, original_target);
}

#[test]
fn restore_preview_ignores_archive_metadata_but_rejects_invalid_configuration() {
    let current = backup();
    let mut target = current.clone();
    target.created_unix_seconds += 1;
    target.application_version = "another-build".into();
    let preview = target.preview_against(&current).unwrap();
    assert!(
        preview
            .files
            .iter()
            .all(|change| change.action == RestoreAction::Unchanged)
    );
    assert_eq!(preview.before, preview.after);
    target.files.insert(
        "mixes.json".into(),
        Some(json!({"outputs":{"personal":["auto","speakers"]}})),
    );
    assert!(target.preview_against(&current).is_err());
    assert!(current.preview_against(&target).is_err());
}

fn media_backup() -> ConfigurationBackup {
    use openwave_core::backup::{SoundboardBackup, encode_blob};
    use sha2::{Digest, Sha256};
    let media = b"managed audio bytes";
    let image = b"managed image bytes";
    let media_id = encode_blob(&Sha256::digest(media));
    let image_id = encode_blob(&Sha256::digest(image));
    let library = json!({
        "schema":1,"output_source":null,"multiple":true,"background_shortcuts":true,"gain":0.6,
        "categories":[{"id":"music","name":"Music"}],
        "sounds":[{"id":"tone","name":"Tone","category":"music","asset":media_id,
            "image":image_id,"frames":48000,"shortcut":"F8",
            "playback":{"mode":"loop","start":48,"end":47952,"fade_in":48,"fade_out":48,"gain":0.4}}]
    });
    let mut result = backup();
    result.schema = 2;
    result.soundboard = Some(SoundboardBackup {
        library: Some(library),
        media: [(media_id, encode_blob(media))].into(),
        artwork: [(image_id, encode_blob(image))].into(),
    });
    result
}

#[test]
fn media_archive_preserves_library_and_deduplicated_referenced_bytes() {
    let archive = media_backup();
    let bytes = archive.encode().unwrap();
    assert_eq!(ConfigurationBackup::decode(&bytes).unwrap(), archive);
    let preview = archive.preview_against(&backup()).unwrap();
    assert_eq!(preview.files.last().unwrap().name, "soundboard.json");
    assert_eq!(preview.files.last().unwrap().action, RestoreAction::Create);
    // Schema 1 previews do not promise to alter a library they never contained.
    assert_eq!(
        backup().preview_against(&archive).unwrap().files.len(),
        CONFIG_FILES.len()
    );
    // Legacy files without a Soundboard field remain readable.
    let legacy = backup().encode().unwrap();
    assert!(!String::from_utf8_lossy(&legacy).contains("soundboard"));
    assert!(
        ConfigurationBackup::decode(&legacy)
            .unwrap()
            .soundboard
            .is_none()
    );
}

#[test]
fn media_archive_rejects_missing_extra_corrupt_and_path_like_assets() {
    let original = media_backup();
    let mut missing = original.clone();
    missing.soundboard.as_mut().unwrap().media.clear();
    assert!(missing.encode().is_err());
    let mut extra = original.clone();
    extra
        .soundboard
        .as_mut()
        .unwrap()
        .media
        .insert("../outside".into(), "00".into());
    assert!(extra.encode().is_err());
    let mut corrupt = original.clone();
    *corrupt
        .soundboard
        .as_mut()
        .unwrap()
        .media
        .values_mut()
        .next()
        .unwrap() = "00".into();
    assert!(corrupt.encode().is_err());
    let mut bad_library = original.clone();
    bad_library
        .soundboard
        .as_mut()
        .unwrap()
        .library
        .as_mut()
        .unwrap()["sounds"][0]["asset"] = json!("../outside");
    assert!(bad_library.encode().is_err());
    let mut no_library = original.clone();
    no_library.soundboard.as_mut().unwrap().library = None;
    assert!(no_library.encode().is_err());
    let mut legacy = original;
    legacy.schema = 1;
    assert!(legacy.encode().is_err());
}

#[test]
fn media_blob_decoding_is_bounded_and_canonical() {
    use openwave_core::backup::{decode_blob, encode_blob};
    assert_eq!(
        decode_blob(&encode_blob(&[0, 128, 255]), 3).unwrap(),
        [0, 128, 255]
    );
    for (encoded, limit) in [("", 1), ("0", 1), ("GG", 1), ("FF", 1), ("0000", 1)] {
        assert!(decode_blob(encoded, limit).is_err());
    }
}
