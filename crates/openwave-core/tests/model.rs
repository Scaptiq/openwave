use openwave_core::model::*;
use serde_json::json;

#[test]
fn mix_controls_publish_only_current_mix_targets_with_effective_master_state() {
    let mut snapshot = AppSnapshot::default();
    let desired = std::sync::Arc::make_mut(&mut snapshot.desired);
    desired.mixes = default_mixes();
    desired.matrix = MatrixState::from_value(json!({
        "volumes": {
            "record": {"volume":0.375,"muted":true,"future":"local only"},
            "retired": {"volume":0.25,"muted":true}
        }
    }))
    .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&snapshot.action_control_mixes().unwrap())
            .unwrap(),
        json!({"mixes": [
            {"id":"personal","name":"Personal Mix","level":1.0,"muted":false},
            {"id":"chat","name":"Chat Mix","level":1.0,"muted":false},
            {"id":"record","name":"Record Mix","level":0.375,"muted":true}
        ]})
    );
}

#[test]
fn obs_connection_preferences_default_safely_and_never_admit_password_fields() {
    let legacy = Preferences::from_value(json!({"custom":"preserve"})).unwrap();
    assert_eq!(legacy.obs, ObsPreferences::default());
    assert!(!legacy.obs.auto_connect);
    for port in [1, 4455, 65535] {
        let preferences = Preferences::from_value(json!({"obs":{"port":port,"auto_connect":true,"automatic_backups":false},"custom":"preserve"})).unwrap();
        assert_eq!(preferences.obs.port, port);
        let saved = serde_json::to_value(&preferences).unwrap();
        assert_eq!(saved["custom"], "preserve");
        assert_eq!(Preferences::from_value(saved).unwrap(), preferences);
    }
    for invalid in [
        json!({"port":0}),
        json!({"port":65536}),
        json!({"port":"4455"}),
        json!({"auto_connect":"true"}),
        json!({"password":"must never be saved here"}),
    ] {
        assert!(Preferences::from_value(json!({"obs":invalid})).is_err());
    }
}

#[test]
fn appearance_preference_defaults_to_dark_and_roundtrips() {
    let legacy = Preferences::from_value(json!({"custom":"keep"})).unwrap();
    assert_eq!(legacy.appearance, AppearancePreference::Dark);
    assert_eq!(
        Preferences::default().appearance,
        AppearancePreference::Dark
    );
    for (wire, choice) in [
        ("dark", AppearancePreference::Dark),
        ("system", AppearancePreference::System),
        ("light", AppearancePreference::Light),
    ] {
        let preferences =
            Preferences::from_value(json!({"appearance":wire,"custom":"keep"})).unwrap();
        assert_eq!(preferences.appearance, choice);
        let encoded = serde_json::to_value(&preferences).unwrap();
        assert_eq!(encoded["appearance"], wire);
        assert_eq!(encoded["custom"], "keep");
        assert_eq!(Preferences::from_value(encoded).unwrap(), preferences);
    }
    assert!(Preferences::from_value(json!({"appearance": "unknown"})).is_err());
}

#[test]
fn language_preference_is_typed_roundtrips_and_preserves_extension_fields() {
    let defaults = Preferences::from_value(json!({"custom":"keep"})).unwrap();
    assert_eq!(defaults.language, LanguagePreference::System);
    for (wire, choice) in [
        ("system", LanguagePreference::System),
        ("en", LanguagePreference::English),
        ("de", LanguagePreference::German),
    ] {
        let preferences =
            Preferences::from_value(json!({"language":wire,"custom":"keep"})).unwrap();
        assert_eq!(preferences.language, choice);
        let encoded = serde_json::to_value(&preferences).unwrap();
        assert_eq!(encoded["language"], wire);
        assert_eq!(encoded["custom"], "keep");
        assert_eq!(Preferences::from_value(encoded).unwrap(), preferences);
    }
    for invalid in [
        json!(false),
        json!(null),
        json!("fr"),
        json!("de_DE"),
        json!(""),
    ] {
        assert!(Preferences::from_value(json!({"language":invalid})).is_err());
    }
}

#[test]
fn system_language_resolution_uses_supported_priority_and_never_mutates_environment() {
    for names in [vec!["de_DE.UTF-8", "de", "C"], vec!["fr_FR", "de-AT", "en"]] {
        assert_eq!(
            LanguagePreference::System.resolve(names),
            UiLanguage::German
        );
    }
    assert_eq!(
        LanguagePreference::System.resolve(["en_GB.UTF-8", "de"]),
        UiLanguage::English
    );
    for names in [
        vec!["C"],
        vec!["fr_FR", "ja_JP"],
        vec![],
        vec!["default", "deceptive"],
    ] {
        assert_eq!(
            LanguagePreference::System.resolve(names),
            UiLanguage::English
        );
    }
    assert_eq!(
        LanguagePreference::German.resolve(["en_US"]),
        UiLanguage::German
    );
    assert_eq!(
        LanguagePreference::English.resolve(["de_DE"]),
        UiLanguage::English
    );
}

#[test]
fn remote_soundboard_state_distinguishes_unavailable_and_omits_managed_assets() {
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Library, Sound},
    };
    let mut snapshot = AppSnapshot::default();
    let unavailable: serde_json::Value =
        serde_json::from_str(&snapshot.action_soundboard().unwrap()).unwrap();
    assert_eq!(unavailable["available"], false);
    assert_eq!(unavailable["can_undo"], false);
    assert_eq!(unavailable["can_redo"], false);
    assert!(unavailable["error"].is_string());
    let mut library = Library::default();
    library.sounds.push(Sound {
        id: "sound".into(),
        name: "Applause".into(),
        category: None,
        asset: "a".repeat(64),
        image: Some("b".repeat(64)),
        frames: 48000,
        playback: Playback {
            mode: PlaybackMode::Loop,
            start: 0,
            end: 48000,
            fade_in: 0,
            fade_out: 0,
            gain: 0.5,
        },
        shortcut: None,
    });
    snapshot.soundboard = Observation::Known(std::sync::Arc::new(library));
    snapshot.soundboard_loading = Some("sound".into());
    snapshot.soundboard_voices = 2;
    snapshot.soundboard_can_undo = true;
    snapshot.soundboard_can_redo = true;
    snapshot.soundboard_progress =
        std::sync::Arc::new(vec![openwave_core::soundboard::VoiceProgress {
            sound: "sound".into(),
            position: 24000,
            start: 0,
            end: 48000,
        }]);
    snapshot.errors = std::sync::Arc::new(vec![
        OperationIssue {
            target: "soundboard-command".into(),
            message: "Sound changed; review it before removing".into(),
        },
        OperationIssue {
            target: "command".into(),
            message: "Unrelated mixer failure".into(),
        },
    ]);
    let text = snapshot.action_soundboard().unwrap();
    assert!(!text.contains(&"a".repeat(64)) && !text.contains(&"b".repeat(64)));
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(state["available"], true);
    assert_eq!(state["loading_sound"], "sound");
    assert_eq!(state["active_voices"], 2);
    assert_eq!(state["can_undo"], true);
    assert_eq!(state["can_redo"], true);
    assert_eq!(state["progress"][0]["position"], 24000);
    assert_eq!(state["progress"][0]["sound"], "sound");
    assert_eq!(state["sounds"][0]["id"], "sound");
    assert_eq!(state["sounds"][0]["playback"]["gain"], 0.5);
    assert!(state["sounds"][0].get("asset").is_none());
    assert_eq!(state["errors"].as_array().unwrap().len(), 1);
    assert_eq!(state["errors"][0]["target"], "soundboard-command");
}

#[test]
fn legacy_binding_is_one_identity_even_with_commas() {
    let data = json!({"music": {"match_app_name":"  Player, Classical  ", "level":"0.375", "custom":{"keep":true}}, "voice": {"match_app_names":[" One ","One","", "Two"],"match_app_name":"ignored"}});
    let records = normalize_sources(data).unwrap();
    assert_eq!(
        records.keys().map(SourceId::as_str).collect::<Vec<_>>(),
        ["music", "voice"]
    );
    assert_eq!(records["music"].match_app_names, ["Player, Classical"]);
    assert_eq!(records["voice"].match_app_names, ["One", "Two"]);
    assert_eq!(records["music"].level, 0.375);
    let saved = serde_json::to_value(&records).unwrap();
    assert_eq!(saved["music"]["custom"], json!({"keep":true}));
    assert!(saved["music"].get("match_app_name").is_none());
    assert_eq!(normalize_sources(saved).unwrap(), records);
}

#[test]
fn group_loading_keeps_only_first_open_in_source_order() {
    let records = normalize_sources(
        json!({"z": {"group":" Room "}, "a": {"group":"Room"}, "b": {"group":"Elsewhere"}}),
    )
    .unwrap();
    assert!(!records["z"].muted);
    assert!(records["a"].muted);
    assert!(!records["b"].muted);
    let all_muted = normalize_sources(
        json!({"a":{"group":"Room","muted":true},"b":{"group":"Room","muted":true}}),
    )
    .unwrap();
    assert!(all_muted.values().all(|source| source.muted));
}

#[test]
fn stable_ids_and_sink_names_reject_ambiguous_topology() {
    assert!(normalize_sources(json!({"bad.id":{}})).is_err());
    assert!(normalize_sources(json!({"valid":{"id":"another"}})).is_err());
    assert!(
        normalize_mixes(json!({"one":{"sink":"openwave_shared"},"two":{"sink":"openwave_shared"}}))
            .is_err()
    );
    assert!(normalize_mixes(json!({"one":{"sink":"openwave_capture_one"}})).is_err());
    assert!(serde_json::from_value::<SourceId>(json!("../other")).is_err());
}

#[test]
fn explicit_empty_definitions_do_not_become_default_routes() {
    assert!(normalize_mixes(json!({})).unwrap().is_empty());
    let defaults = default_mixes();
    assert_eq!(
        defaults
            .values()
            .map(|mix| mix.sink.as_str())
            .collect::<Vec<_>>(),
        [
            "openwave_personal_mix",
            "openwave_chat_mix",
            "openwave_record_mix"
        ]
    );
}

#[test]
fn matrix_migration_preserves_small_existing_send_and_extensions() {
    let state = MatrixState::from_value(json!({"music.personal":{"volume":"0.005","muted":false,"annotation":"keep"},"output":"legacy_headphones","outputs":{"personal":"chosen_headphones"},"custom":[1,2]})).unwrap();
    assert_eq!(state.cells["music.personal"].volume, 0.005);
    assert_eq!(
        state.output(&MixId::new("personal").unwrap()),
        "chosen_headphones"
    );
    assert_eq!(send_level(0.005).unwrap(), 0.0);
    let saved = state.to_value().unwrap();
    assert_eq!(saved["music.personal"]["annotation"], "keep");
    assert_eq!(saved["custom"], json!([1, 2]));
    assert_eq!(saved["volumes"], json!({}));
    assert_eq!(MatrixState::from_value(saved).unwrap(), state);
}

#[test]
fn legacy_output_is_validated_after_canonical_override() {
    assert!(MatrixState::from_value(json!({"output":""})).is_err());
    assert!(
        MatrixState::from_value(json!({"output":"headphones","outputs":{"personal":""}})).is_err()
    );
    let state =
        MatrixState::from_value(json!({"output":"","outputs":{"personal":"chosen_headphones"}}))
            .unwrap();
    assert_eq!(
        state.output(&MixId::new("personal").unwrap()),
        "chosen_headphones"
    );
    assert_eq!(
        MatrixState::from_value(state.to_value().unwrap()).unwrap(),
        state
    );
    let legacy = MatrixState::from_value(json!({"output":"legacy_headphones"})).unwrap();
    assert_eq!(
        legacy.output(&MixId::new("personal").unwrap()),
        "legacy_headphones"
    );
    assert_eq!(
        MatrixState::from_value(legacy.to_value().unwrap()).unwrap(),
        legacy
    );
}

#[test]
fn legacy_numeric_coercion_does_not_weaken_new_command_validation() {
    assert_eq!(
        normalize_sources(json!({"one":{"level":true}})).unwrap()["one"].level,
        1.0
    );
    assert!(command_level(f64::NAN).is_err());
    assert!(command_level(1.1).is_err());
    assert!(normalize_sources(json!({"one":{"muted":"false"}})).is_err());
    assert!(MatrixState::from_value(json!({"one.two":{"volume":"NaN"}})).is_err());
}

#[test]
fn malformed_preferences_fail_instead_of_becoming_truthy() {
    assert!(Preferences::from_value(json!({"maximized":"false"})).is_err());
    assert!(Preferences::from_value(json!({"gain_locked":1})).is_err());
    assert!(Preferences::from_value(json!({"offered_capture_nodes":[1]})).is_err());
    assert!(Preferences::from_value(json!({"layout":"diagonal"})).is_err());
    assert!(Preferences::from_value(json!({"layout":2})).is_err());
    let prefs = Preferences::from_value(json!({
        "width":1,"height":100,"layout":"compact_horizontal","extension":{"keep":true}
    }))
    .unwrap();
    assert_eq!((prefs.width, prefs.height), (820, 480));
    assert_eq!(prefs.layout, MixerLayout::CompactHorizontal);
    assert_eq!(
        serde_json::to_value(prefs).unwrap()["extension"],
        json!({"keep":true})
    );
    assert_eq!(
        Preferences::from_value(json!({})).unwrap().layout,
        MixerLayout::Matrix
    );
}

#[test]
fn public_snapshot_omits_private_bindings_and_keeps_silent_cells() {
    let sources = normalize_sources(json!({"music":{"name":"Music","match_app_names":["private application"],"private_serial":"secret"}})).unwrap();
    let snapshot = AppSnapshot {
        desired: std::sync::Arc::new(DesiredState {
            sources,
            mixes: default_mixes(),
            ..DesiredState::default()
        }),
        ..AppSnapshot::default()
    };
    let encoded = snapshot.action_snapshot().unwrap();
    let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert!(!encoded.contains("private application"));
    assert!(!encoded.contains("secret"));
    assert_eq!(value["sources"][0]["id"], "music");
    assert_eq!(
        value["cells"]["music.personal"],
        json!({"volume":0.0,"muted":false})
    );
    assert_eq!(value["outputs"]["personal"], "auto");
    assert_eq!(value["outputs"]["chat"], "none");
    assert_eq!(value["volumes"], json!({}));
}

#[test]
fn horizontal_compact_mixer_keeps_its_own_mix_choice() {
    use openwave_core::model::{CompactMixerView, MixId, MixerLayout, Preferences};
    let record = CompactMixerView::Mix(MixId::new("record").unwrap());
    let mut preferences = Preferences::from_value(json!({"compact_view":"all_channels"})).unwrap();
    assert_eq!(
        preferences.compact_view_for(MixerLayout::CompactHorizontal),
        &CompactMixerView::AllChannels
    );
    preferences.compact_view_horizontal = Some(record.clone());
    assert_eq!(
        preferences.compact_view_for(MixerLayout::CompactHorizontal),
        &record
    );
    assert_eq!(
        preferences.compact_view_for(MixerLayout::CompactVertical),
        &CompactMixerView::AllChannels
    );
    let restored = Preferences::from_value(serde_json::to_value(&preferences).unwrap()).unwrap();
    assert_eq!(restored.compact_view_horizontal, Some(record));
}

#[test]
fn default_device_locks_round_trip_and_stay_out_of_unlocked_preferences() {
    let unlocked = Preferences::from_value(json!({})).unwrap();
    assert_eq!(unlocked.locked_default_output, None);
    let saved = serde_json::to_value(&unlocked).unwrap();
    assert!(saved.get("locked_default_output").is_none());
    assert!(saved.get("locked_default_input").is_none());

    let locked = Preferences::from_value(json!({
        "locked_default_output": "alsa_output.usb-headset",
        "locked_default_input": "alsa_input.usb-wave"
    }))
    .unwrap();
    assert_eq!(
        locked.locked_default_output.as_deref(),
        Some("alsa_output.usb-headset")
    );
    assert_eq!(
        locked.locked_default_input.as_deref(),
        Some("alsa_input.usb-wave")
    );
    assert!(locked.extra.is_empty());
    let saved = serde_json::to_value(&locked).unwrap();
    assert_eq!(Preferences::from_value(saved).unwrap(), locked);
}
