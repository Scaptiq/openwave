use openwave_core::backup::{CONFIG_FILES, ConfigurationBackup};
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
