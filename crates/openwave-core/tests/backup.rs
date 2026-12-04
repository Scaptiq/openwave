use openwave_core::backup::{CONFIG_FILES, ConfigurationBackup, RestoreAction};
use serde_json::json;

fn backup() -> ConfigurationBackup {
    ConfigurationBackup {
        schema: 1,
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
