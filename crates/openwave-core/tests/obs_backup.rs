use openwave_core::{
    model::{ErrorCode, Mix, MixId, Mixes},
    obs_backup::{
        DeviceBinding, DeviceChoice, DeviceResolution, MAX_ARCHIVE_BYTES, MAX_INPUTS, MonitorType,
        ObsAudioArchive, ObsAudioInput, SCHEMA, resolve_device, select_device,
    },
    routing::mix_capture_name,
};
use serde_json::{Value, json};

fn input(name: &str) -> ObsAudioInput {
    ObsAudioInput {
        name: name.into(),
        uuid: None,
        kind: "pulse_input_capture".into(),
        muted: false,
        volume_mul: 0.125,
        tracks: [true, false, true, false, false, true],
        balance: 0.4,
        sync_offset_ms: -125,
        monitor_type: MonitorType::MonitorAndOutput,
        device: Some(DeviceBinding {
            value: "alsa_input.usb-physical-mic".into(),
            label: Some("Mikrofon 🎙️".into()),
            openwave_mix: None,
        }),
    }
}

fn archive() -> ObsAudioArchive {
    ObsAudioArchive {
        schema: SCHEMA,
        created_unix_seconds: 123,
        obs_version: "28.0.0".into(),
        websocket_version: "5.0.0".into(),
        platform: "linux".into(),
        scene_collection: "Streaming 日本語".into(),
        inputs: vec![input("Mikrofon – 配信")],
    }
}

fn option(value: &str, label: &str, enabled: bool) -> DeviceChoice {
    DeviceChoice {
        value: value.into(),
        label: label.into(),
        enabled,
    }
}

#[test]
fn portable_audio_roundtrip_preserves_all_tracks_silence_unicode_and_legacy_identity() {
    let mut original = archive();
    let mut browser = input("Browser alerts");
    browser.kind = "browser_source".into();
    browser.device = None;
    browser.uuid = Some("new-obs-source-uuid".into());
    browser.muted = true;
    browser.volume_mul = 0.0;
    browser.tracks = [false; 6];
    browser.monitor_type = MonitorType::None;
    original.inputs.push(browser);
    let restored = ObsAudioArchive::decode(&original.encode().unwrap()).unwrap();
    assert_eq!(restored, original);
    assert_eq!(
        restored.inputs[0].uuid, None,
        "OBS 28 identity needs no UUID"
    );
    assert_eq!(
        restored.inputs[0].tracks,
        [true, false, true, false, false, true]
    );
    assert_eq!(restored.inputs[1].volume_mul, 0.0);
    assert_eq!(restored.inputs[1].tracks, [false; 6]);
}

#[test]
fn malformed_foreign_secret_bearing_or_incomplete_archives_never_become_restore_data() {
    let valid = serde_json::to_value(archive()).unwrap();
    for (field, value) in [
        ("password", json!("do-not-import")),
        ("inputSettings", json!({"url":"https://private.invalid"})),
        ("filters", json!([])),
    ] {
        let mut changed = valid.clone();
        changed["inputs"][0][field] = value;
        assert!(ObsAudioArchive::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
    let mut changed = valid.clone();
    changed["password"] = json!("do-not-import");
    assert!(ObsAudioArchive::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
    for tracks in [json!([true]), json!(vec![true; 7]), json!({"1":true})] {
        let mut changed = valid.clone();
        changed["inputs"][0]["tracks"] = tracks;
        assert!(ObsAudioArchive::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
    let mut changed = valid.clone();
    changed["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("muted");
    assert!(ObsAudioArchive::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
    assert!(ObsAudioArchive::decode(b"{}").is_err());
    assert!(ObsAudioArchive::decode(&vec![b' '; MAX_ARCHIVE_BYTES + 1]).is_err());
    let mut changed = archive();
    changed.schema += 1;
    assert_eq!(changed.validate().unwrap_err().code, ErrorCode::Unsupported);
}

#[test]
fn duplicate_names_and_uuids_are_rejected_without_folding_distinct_obs_names() {
    let mut value = archive();
    value.inputs.push(value.inputs[0].clone());
    assert!(value.validate().is_err());
    value.inputs[1].name = "Another microphone".into();
    value.inputs[0].uuid = Some("same-source".into());
    value.inputs[1].uuid = Some("same-source".into());
    assert!(value.validate().is_err());
    value.inputs[0].name = "VOICE".into();
    value.inputs[1].name = "voice".into();
    value.inputs[1].uuid = None;
    value.validate().unwrap();
    value.inputs[1].uuid = Some(String::new());
    assert!(value.validate().is_err());
}

#[test]
fn obs_setter_ranges_accept_negative_sync_and_gain_above_unity_without_clamping() {
    let mut value = input("Mic");
    for (gain, balance, offset) in [(0.0, 0.0, -950), (20.0, 1.0, 20_000)] {
        value.volume_mul = gain;
        value.balance = balance;
        value.sync_offset_ms = offset;
        value.validate().unwrap();
    }
    for gain in [f64::NAN, f64::INFINITY, -0.01, 20.01] {
        value.volume_mul = gain;
        assert!(value.validate().is_err());
    }
    value.volume_mul = 1.0;
    for balance in [f64::NAN, f64::NEG_INFINITY, -0.01, 1.01] {
        value.balance = balance;
        assert!(value.validate().is_err());
    }
    value.balance = 0.5;
    for offset in [-951, 20_001, i64::MIN, i64::MAX] {
        value.sync_offset_ms = offset;
        assert!(value.validate().is_err());
    }
}

#[test]
fn input_and_text_bounds_reject_oversized_or_control_character_identifiers() {
    let mut value = archive();
    value.inputs = (0..=MAX_INPUTS)
        .map(|id| input(&format!("Mic {id}")))
        .collect();
    assert!(value.validate().is_err());
    for name in [
        String::new(),
        "a".repeat(1025),
        "micro\0phone".into(),
        "micro\nphone".into(),
    ] {
        let mut value = input("Mic");
        value.name = name;
        assert!(value.validate().is_err());
    }
    let mut value = input("Mic");
    value.kind = "browser_source".into();
    assert!(
        value.validate().is_err(),
        "opaque plugin settings are not device bindings"
    );
    value.device = None;
    value.validate().unwrap();
}

#[test]
fn monitor_enum_preserves_wire_names_and_rejects_unknown_modes() {
    for mode in [
        MonitorType::None,
        MonitorType::MonitorOnly,
        MonitorType::MonitorAndOutput,
    ] {
        let encoded = serde_json::to_value(mode).unwrap();
        assert_eq!(encoded, Value::String(mode.as_str().into()));
        assert_eq!(
            serde_json::from_value::<MonitorType>(encoded).unwrap(),
            mode
        );
    }
    assert!(serde_json::from_value::<MonitorType>(json!("monitor_only")).is_err());
}

#[test]
fn unavailable_devices_never_relink_by_friendly_label_or_implicit_default() {
    let binding = DeviceBinding {
        value: "old-device".into(),
        label: Some("Same friendly name".into()),
        openwave_mix: None,
    };
    let choices = vec![
        option("old-device", "Old microphone", false),
        option("new-a", "Same friendly name", true),
        option("new-b", "Same friendly name", true),
        option("default", "Default", true),
    ];
    assert_eq!(
        resolve_device("pulse_input_capture", &binding, &choices, &Mixes::new()).unwrap(),
        DeviceResolution::NeedsSelection
    );
    assert_eq!(select_device("new-b", &choices).unwrap(), "new-b");
    assert!(select_device("Same friendly name", &choices).is_err());
    assert!(select_device("old-device", &choices).is_err());
    assert!(select_device("not-advertised", &choices).is_err());
    assert!(select_device("default", &[]).is_err());
}

#[test]
fn explicit_mix_relink_uses_the_correct_live_input_or_output_namespace() {
    let mut mix = Mix::new("Streaming".into());
    mix.id = MixId::new("stream").unwrap();
    mix.sink = "openwave_stream_mix".into();
    let mixes: Mixes = [(mix.id.clone(), mix.clone())].into_iter().collect();
    let mut binding = DeviceBinding {
        value: "retired-endpoint".into(),
        label: Some("Streaming".into()),
        openwave_mix: Some(mix.id.clone()),
    };
    let source = mix_capture_name(&mix.id);
    let monitor = format!("{}.monitor", mix.sink);
    let input_choices = vec![option(&source, "Streaming", true)];
    let output_choices = vec![option(&monitor, "Streaming", true)];
    assert_eq!(
        resolve_device("pulse_input_capture", &binding, &input_choices, &mixes).unwrap(),
        DeviceResolution::OpenWaveMix(source)
    );
    assert_eq!(
        resolve_device("pulse_output_capture", &binding, &output_choices, &mixes).unwrap(),
        DeviceResolution::OpenWaveMix(monitor)
    );
    assert_eq!(
        resolve_device("pulse_input_capture", &binding, &output_choices, &mixes).unwrap(),
        DeviceResolution::NeedsSelection
    );
    assert_eq!(
        resolve_device("pulse_output_capture", &binding, &input_choices, &mixes).unwrap(),
        DeviceResolution::NeedsSelection
    );
    assert_eq!(
        resolve_device(
            "pulse_input_capture",
            &binding,
            &input_choices,
            &Mixes::new()
        )
        .unwrap(),
        DeviceResolution::NeedsSelection
    );
    binding.openwave_mix = None;
    assert_eq!(
        resolve_device("pulse_input_capture", &binding, &input_choices, &mixes).unwrap(),
        DeviceResolution::NeedsSelection
    );
}

#[test]
fn an_enabled_saved_value_wins_over_a_new_mix_mapping_and_disabled_items_do_not() {
    let binding = DeviceBinding {
        value: "existing-physical-source".into(),
        label: None,
        openwave_mix: Some(MixId::new("stream").unwrap()),
    };
    let choices = [
        option(&binding.value, "Existing source", true),
        option("", "Unavailable", false),
    ];
    assert_eq!(
        resolve_device("pulse_input_capture", &binding, &choices, &Mixes::new()).unwrap(),
        DeviceResolution::Available(binding.value.clone())
    );
    assert!(resolve_device("browser_source", &binding, &choices, &Mixes::new()).is_err());
}
