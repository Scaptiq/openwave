use super::super::client::ObsResult;
use super::*;
use openwave_core::model::Mix;

#[derive(Clone, Copy)]
enum Failure {
    Reject,
    ApplyThenDisconnect,
    CancelAfterApply,
}
struct Fixture {
    inputs: Vec<ObsAudioInput>,
    devices: Vec<DeviceChoice>,
    calls: Vec<(String, Value)>,
    fail: Option<(&'static str, Failure)>,
    cancelled: bool,
    legacy: bool,
    omit_device_override: bool,
    collection: String,
    platform: String,
    settings: Value,
    video_present: bool,
    unsupported_audio_request: Option<&'static str>,
    list_reads: usize,
    edit_on_list: Option<usize>,
    fail_verification: bool,
    switch_after_first_set: bool,
    drift_after_set: bool,
    lose_device_before_write: Option<PathBuf>,
    lose_device_after_set: Option<bool>,
}
fn input(name: &str, kind: &str) -> ObsAudioInput {
    ObsAudioInput {
        name: name.into(),
        uuid: Some(format!("uuid-{name}")),
        kind: kind.into(),
        muted: false,
        volume_mul: 1.0,
        tracks: [true, false, false, false, false, false],
        balance: 0.5,
        sync_offset_ms: 0,
        monitor_type: MonitorType::None,
        device: is_pulse(kind).then(|| DeviceBinding {
            value: "old-device".into(),
            label: None,
            openwave_mix: None,
        }),
    }
}
impl Fixture {
    fn new() -> Self {
        Self {
            inputs: vec![
                input("Microphone", "pulse_input_capture"),
                input("Browser", "browser_source"),
            ],
            devices: vec![
                DeviceChoice {
                    value: "old-device".into(),
                    label: "Same friendly label".into(),
                    enabled: true,
                },
                DeviceChoice {
                    value: "new-device".into(),
                    label: "Same friendly label".into(),
                    enabled: true,
                },
                DeviceChoice {
                    value: "disabled-device".into(),
                    label: "Offline".into(),
                    enabled: false,
                },
                DeviceChoice {
                    value: "default".into(),
                    label: "Default".into(),
                    enabled: true,
                },
            ],
            calls: Vec::new(),
            fail: None,
            cancelled: false,
            legacy: false,
            omit_device_override: false,
            collection: "Streaming".into(),
            platform: "linux".into(),
            settings: json!({"video_mode":"preserve-video","private_fixture_setting":"not-in-audio-archive"}),
            video_present: true,
            unsupported_audio_request: None,
            list_reads: 0,
            edit_on_list: None,
            fail_verification: false,
            switch_after_first_set: false,
            drift_after_set: false,
            lose_device_before_write: None,
            lose_device_after_set: None,
        }
    }
    fn setters(&self) -> Vec<&str> {
        self.calls
            .iter()
            .filter(|(kind, _)| kind.starts_with("Set"))
            .map(|(kind, _)| kind.as_str())
            .collect()
    }
    fn changed_archive(&mut self) -> ObsAudioArchive {
        let mut archive = capture(self).unwrap();
        let target = &mut archive.inputs[1]; // alphabetical capture: Browser, Microphone
        assert_eq!(target.name, "Microphone");
        target.device.as_mut().unwrap().value = "new-device".into();
        target.muted = true;
        target.volume_mul = 0.7;
        target.tracks = [false, true, true, false, false, true];
        target.balance = 0.3;
        target.sync_offset_ms = -120;
        target.monitor_type = MonitorType::MonitorOnly;
        archive
    }
}
impl ObsRequest for Fixture {
    fn check(&self) -> Result<()> {
        if self.cancelled {
            Err(OperationError::new(
                ErrorCode::Cancelled,
                "Cancelled fixture operation",
            ))
        } else {
            Ok(())
        }
    }
    fn request(&mut self, kind: &str, data: Value) -> ObsResult<Value> {
        self.calls.push((kind.into(), data.clone()));
        if self.fail_verification && kind == "GetInputVolume" && self.setters().len() == 7 {
            return Err(ObsError {
                error: OperationError::unavailable("Verification connection lost"),
                status: None,
                outcome_unknown: true,
            });
        }
        if self.legacy {
            assert!(data.get("inputUuid").is_none(), "old OBS must use names");
        }
        if kind == "GetVersion" {
            return Ok(
                json!({"obsVersion":"28.0.0","obsWebSocketVersion":"5.0.0","platform":self.platform,
                "availableRequests":READ_REQUESTS.iter().chain(WRITE_REQUESTS).collect::<Vec<_>>()}),
            );
        }
        if kind == "GetSceneCollectionList" {
            return Ok(json!({"currentSceneCollectionName":self.collection}));
        }
        if kind == "GetInputList" {
            self.list_reads += 1;
            if self.edit_on_list == Some(self.list_reads) {
                self.inputs[0].volume_mul = 0.4;
            }
            let mut list: Vec<_> = self.inputs.iter().map(|input| {
                if self.legacy { json!({"inputName":input.name,"inputKind":input.kind}) }
                else { json!({"inputName":input.name,"inputKind":input.kind,"inputUuid":input.uuid}) }
            }).collect();
            if self.video_present {
                list.push(json!({"inputName":"Video","inputKind":"image_source"}));
            }
            return Ok(json!({"inputs":list}));
        }
        if kind == "GetInputDefaultSettings" {
            return Ok(json!({"defaultInputSettings":{"device_id":"default"}}));
        }
        if data["inputName"] == "Video" && kind == "GetInputVolume" {
            return Err(ObsError::rejected(kind, 604));
        }
        if self.unsupported_audio_request == Some(kind) {
            return Err(ObsError::rejected(kind, 604));
        }
        let index = self
            .inputs
            .iter()
            .position(|input| {
                data["inputName"].as_str() == Some(input.name.as_str())
                    || input
                        .uuid
                        .as_deref()
                        .is_some_and(|id| data["inputUuid"].as_str() == Some(id))
            })
            .ok_or_else(|| ObsError::rejected(kind, 600))?;
        if kind == "GetInputPropertiesListPropertyItems" {
            let response = json!({"propertyItems":self.devices.iter().map(|choice|json!({"itemName":choice.label,"itemValue":choice.value,"itemEnabled":choice.enabled})).collect::<Vec<_>>()});
            // Return a valid device proof, then simulate a hot-unplug before
            // the subsequent binding request. Consecutive queries after the
            // durable before-image identify the readback and admission proofs.
            if self
                .lose_device_before_write
                .as_ref()
                .is_some_and(|path| path.exists())
                && self
                    .calls
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|(previous, _)| previous == kind)
            {
                self.devices.retain(|choice| choice.value != "new-device");
            }
            return Ok(response);
        }
        if kind == "GetInputSettings" {
            let mut settings = self.settings.clone();
            if !self.omit_device_override {
                settings["device_id"] = json!(self.inputs[index].device.as_ref().unwrap().value);
            }
            return Ok(json!({"inputKind":self.inputs[index].kind,"inputSettings":settings}));
        }
        let failure = self
            .fail
            .filter(|(request, _)| *request == kind)
            .map(|(_, mode)| mode);
        if matches!(failure, Some(Failure::Reject)) {
            return Err(ObsError::rejected(kind, 402));
        }
        let input = &mut self.inputs[index];
        let response = match kind {
            "GetInputVolume" => json!({"inputVolumeMul":input.volume_mul}),
            "GetInputMute" => json!({"inputMuted":input.muted}),
            "GetInputAudioBalance" => json!({"inputAudioBalance":input.balance}),
            "GetInputAudioSyncOffset" => json!({"inputAudioSyncOffset":input.sync_offset_ms}),
            "GetInputAudioMonitorType" => json!({"monitorType":input.monitor_type}),
            "GetInputAudioTracks" => {
                let tracks: Map<_, _> = input
                    .tracks
                    .iter()
                    .enumerate()
                    .map(|(i, enabled)| ((i + 1).to_string(), json!(enabled)))
                    .collect();
                json!({"inputAudioTracks":tracks})
            }
            "SetInputSettings" => {
                assert_eq!(data["overlay"], true);
                assert_eq!(data["inputSettings"].as_object().unwrap().len(), 1);
                input.device.as_mut().unwrap().value =
                    data["inputSettings"]["device_id"].as_str().unwrap().into();
                json!({})
            }
            "SetInputVolume" => {
                input.volume_mul = data["inputVolumeMul"].as_f64().unwrap() as f32 as f64;
                json!({})
            }
            "SetInputMute" => {
                input.muted = data["inputMuted"].as_bool().unwrap();
                json!({})
            }
            "SetInputAudioBalance" => {
                input.balance = data["inputAudioBalance"].as_f64().unwrap() as f32 as f64;
                json!({})
            }
            "SetInputAudioSyncOffset" => {
                input.sync_offset_ms = data["inputAudioSyncOffset"].as_i64().unwrap();
                json!({})
            }
            "SetInputAudioMonitorType" => {
                input.monitor_type = serde_json::from_value(data["monitorType"].clone()).unwrap();
                json!({})
            }
            "SetInputAudioTracks" => {
                for (i, enabled) in input.tracks.iter_mut().enumerate() {
                    *enabled = data["inputAudioTracks"][(i + 1).to_string()]
                        .as_bool()
                        .unwrap();
                }
                json!({})
            }
            _ => panic!("unexpected fixture request {kind}"),
        };
        if kind.starts_with("Set") && self.switch_after_first_set {
            self.collection = "Changed during restore".into();
        }
        if kind.starts_with("Set") && self.drift_after_set {
            self.inputs[1].muted = true; // Browser was already individually verified.
        }
        if kind.starts_with("Set") {
            match self.lose_device_after_set {
                Some(true) => self.devices.retain(|choice| choice.value != "new-device"),
                Some(false) => {
                    if let Some(choice) = self
                        .devices
                        .iter_mut()
                        .find(|choice| choice.value == "new-device")
                    {
                        choice.enabled = false;
                    }
                }
                None => {}
            }
        }
        match failure {
            Some(Failure::ApplyThenDisconnect) => Err(ObsError {
                error: OperationError::unavailable("Result connection lost"),
                status: None,
                outcome_unknown: true,
            }),
            Some(Failure::CancelAfterApply) => {
                self.cancelled = true;
                Ok(response)
            }
            _ => Ok(response),
        }
    }
}

#[test]
fn capture_includes_all_audio_inputs_but_never_plugin_or_video_settings() {
    let mut fixture = Fixture::new();
    let archive = capture(&mut fixture).unwrap();
    assert_eq!(
        archive
            .inputs
            .iter()
            .map(|v| v.name.as_str())
            .collect::<Vec<_>>(),
        ["Browser", "Microphone"]
    );
    let encoded = String::from_utf8(archive.encode().unwrap()).unwrap();
    assert!(!encoded.contains("private_fixture_setting") && !encoded.contains("preserve-video"));
    assert!(fixture.setters().is_empty());
    fixture.unsupported_audio_request = Some("GetInputAudioTracks");
    assert!(
        capture(&mut fixture).is_err(),
        "a failing audio getter must not silently drop a real input"
    );
}

#[test]
fn legacy_names_and_default_device_settings_are_supported() {
    let mut fixture = Fixture::new();
    fixture.legacy = true;
    fixture.omit_device_override = true;
    let archive = capture(&mut fixture).unwrap();
    assert!(archive.inputs.iter().all(|input| input.uuid.is_none()));
    assert_eq!(archive.inputs[1].device.as_ref().unwrap().value, "default");
    assert!(
        fixture
            .calls
            .iter()
            .any(|(kind, _)| kind == "GetInputDefaultSettings")
    );
}

#[test]
fn edits_between_snapshot_reads_are_rejected_instead_of_archiving_mixed_state() {
    let mut fixture = Fixture::new();
    fixture.edit_on_list = Some(2);
    assert_eq!(capture(&mut fixture).unwrap_err().code, ErrorCode::Busy);
    assert!(fixture.setters().is_empty());
}

#[test]
fn missing_archived_inputs_are_previewed_and_block_the_whole_restore() {
    let mut fixture = Fixture::new();
    let mut archive = fixture.changed_archive();
    archive.inputs[1].uuid = Some("removed-source-uuid".into());
    let preview = inspect(&mut fixture, Arc::new(archive), &Mixes::new()).unwrap();
    let missing = preview
        .inputs
        .iter()
        .find(|row| row.name == "Microphone")
        .unwrap();
    assert!(missing.current_name.is_none() && missing.issue.is_some());
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("before.obs.json");
    assert_eq!(
        restore(&mut fixture, &preview, &BTreeMap::new(), &path)
            .unwrap_err()
            .code,
        ErrorCode::Identity
    );
    assert!(!path.exists() && fixture.setters().is_empty());
}

#[test]
fn stale_audio_replacement_or_collection_rejects_before_any_write() {
    for changed in 0..3 {
        let mut fixture = Fixture::new();
        let target = Arc::new(fixture.changed_archive());
        let preview = inspect(&mut fixture, target, &Mixes::new()).unwrap();
        match changed {
            0 => fixture.inputs[0].muted = true,
            1 => fixture.inputs[0].uuid = Some("replacement".into()),
            _ => fixture.collection = "Different collection".into(),
        }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("before.obs.json");
        let error = restore(&mut fixture, &preview, &BTreeMap::new(), &path).unwrap_err();
        assert_eq!(error.code, ErrorCode::Busy);
        assert!(!path.exists() && fixture.setters().is_empty());
    }
}

#[test]
fn fresh_available_values_control_relink_not_duplicate_labels() {
    let mut fixture = Fixture::new();
    let mut archive = fixture.changed_archive();
    archive.inputs[1].device.as_mut().unwrap().value = "missing-device".into();
    let preview = inspect(&mut fixture, Arc::new(archive), &Mixes::new()).unwrap();
    assert!(
        preview
            .inputs
            .iter()
            .find(|row| row.name == "Microphone")
            .unwrap()
            .suggested_device
            .is_none()
    );
    let root = tempfile::tempdir().unwrap();
    for value in ["Same friendly label", "disabled-device", "missing-device"] {
        let mapping = BTreeMap::from([("Microphone".into(), value.into())]);
        assert!(
            restore(
                &mut fixture,
                &preview,
                &mapping,
                &root.path().join("before.obs.json")
            )
            .is_err()
        );
        assert!(fixture.setters().is_empty());
    }
    fixture
        .devices
        .retain(|device| device.value != "new-device");
    let mapping = BTreeMap::from([("Microphone".into(), "new-device".into())]);
    assert!(
        restore(
            &mut fixture,
            &preview,
            &mapping,
            &root.path().join("before.obs.json")
        )
        .is_err()
    );
    assert!(fixture.setters().is_empty());
}

#[test]
fn restore_is_verified_and_preserves_every_unrelated_setting() {
    let mut fixture = Fixture::new();
    let before = capture(&mut fixture).unwrap();
    let archive = Arc::new(fixture.changed_archive());
    let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
    let settings = fixture.settings.clone();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("before.obs.json");
    let report = restore(&mut fixture, &preview, &BTreeMap::new(), &path).unwrap();
    assert!(report.complete && !report.outcome_unknown);
    assert_eq!(report.completed_requests, 7);
    assert_eq!(report.verified_inputs, ["Browser", "Microphone"]);
    assert!(same_audio(&before, &read_archive(&path).unwrap()));
    assert_eq!(fixture.settings, settings);
    assert!(fixture.video_present);
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert!(
        fixture
            .calls
            .iter()
            .filter(|(kind, _)| kind.starts_with("Set"))
            .all(|(kind, data)| WRITE_REQUESTS.contains(&kind.as_str())
                && (kind != "SetInputSettings" || data["overlay"] == true))
    );
}

#[test]
fn compatible_audio_restores_across_linux_distribution_names() {
    let mut fixture = Fixture::new();
    fixture.platform = "arch".into();
    let mut archive = fixture.changed_archive();
    archive.platform = "ubuntu".into();
    let preview = inspect(&mut fixture, Arc::new(archive), &Mixes::new()).unwrap();
    assert_eq!(preview.archive.platform, "ubuntu");
    assert_eq!(preview.before.platform, "arch");
    assert!(preview.inputs.iter().all(|input| input.issue.is_none()));
    let root = tempfile::tempdir().unwrap();
    let beforeimage = root.path().join("before.obs.json");
    let report = restore(&mut fixture, &preview, &BTreeMap::new(), &beforeimage).unwrap();
    assert!(report.complete && !report.outcome_unknown);
    assert_eq!(report.completed_requests, 7);
    assert_eq!(read_archive(&beforeimage).unwrap().platform, "arch");
    assert_eq!(fixture.inputs[0].uuid.as_deref(), Some("uuid-Microphone"));
    assert_eq!(
        fixture.inputs[0].device.as_ref().unwrap().value,
        "new-device"
    );
}

#[test]
fn rejection_disconnection_and_cancellation_stop_without_retrying() {
    for failure in [
        Failure::Reject,
        Failure::ApplyThenDisconnect,
        Failure::CancelAfterApply,
    ] {
        let mut fixture = Fixture::new();
        let target = Arc::new(fixture.changed_archive());
        let preview = inspect(&mut fixture, target, &Mixes::new()).unwrap();
        fixture.fail = Some(("SetInputVolume", failure));
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("before.obs.json");
        let report = restore(&mut fixture, &preview, &BTreeMap::new(), &path).unwrap();
        assert!(!report.complete && !report.issues.is_empty());
        assert_eq!(
            report.outcome_unknown,
            matches!(failure, Failure::ApplyThenDisconnect)
        );
        assert!(read_archive(&path).is_ok());
        assert_eq!(fixture.setters(), ["SetInputSettings", "SetInputVolume"]);
        assert_eq!(
            fixture.inputs[0].device.as_ref().unwrap().value,
            "new-device"
        );
        assert!(!fixture.inputs[0].muted, "no later setter may be sent");
    }
}

#[test]
fn binding_uses_the_source_or_monitor_namespace_for_the_input_kind() {
    let mut mix = Mix::new("Music".into());
    mix.sink = "custom_music_sink".into();
    let mixes = Mixes::from([(mix.id.clone(), mix.clone())]);
    let mut fixture = Fixture::new();
    let mut archive = capture(&mut fixture).unwrap();
    archive.inputs[1].device.as_mut().unwrap().value = format!("{}.monitor", mix.sink);
    bind_mixes(&mut archive, &mixes);
    assert!(
        archive.inputs[1]
            .device
            .as_ref()
            .unwrap()
            .openwave_mix
            .is_none()
    );
    archive.inputs[1].device.as_mut().unwrap().value = mix_capture_name(&mix.id);
    bind_mixes(&mut archive, &mixes);
    assert_eq!(
        archive.inputs[1].device.as_ref().unwrap().openwave_mix,
        Some(mix.id.clone())
    );
    archive.inputs[1].kind = "pulse_output_capture".into();
    archive.inputs[1].device.as_mut().unwrap().value = format!("{}.monitor", mix.sink);
    bind_mixes(&mut archive, &mixes);
    assert_eq!(
        archive.inputs[1].device.as_ref().unwrap().openwave_mix,
        Some(mix.id)
    );
}

#[test]
fn lost_readback_after_acknowledged_setters_is_an_unknown_outcome() {
    let mut fixture = Fixture::new();
    let archive = Arc::new(fixture.changed_archive());
    let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
    fixture.fail_verification = true;
    let root = tempfile::tempdir().unwrap();
    let report = restore(
        &mut fixture,
        &preview,
        &BTreeMap::new(),
        &root.path().join("before.obs.json"),
    )
    .unwrap();
    assert!(!report.complete && report.outcome_unknown);
    assert_eq!(report.completed_requests, 7);
    assert_eq!(
        fixture.setters().len(),
        7,
        "no setter is automatically retried"
    );
}

#[test]
fn collection_switch_between_setters_stops_before_touching_the_new_collection() {
    let mut fixture = Fixture::new();
    let archive = Arc::new(fixture.changed_archive());
    let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
    fixture.switch_after_first_set = true;
    let root = tempfile::tempdir().unwrap();
    let report = restore(
        &mut fixture,
        &preview,
        &BTreeMap::new(),
        &root.path().join("before.obs.json"),
    )
    .unwrap();
    assert!(!report.complete);
    assert_eq!(fixture.setters(), ["SetInputSettings"]);
    assert_eq!(fixture.inputs[0].volume_mul, 1.0);
}

#[test]
fn earlier_input_drift_cannot_be_reported_as_a_complete_restore() {
    let mut fixture = Fixture::new();
    let archive = Arc::new(fixture.changed_archive());
    let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
    fixture.drift_after_set = true;
    let root = tempfile::tempdir().unwrap();
    let report = restore(
        &mut fixture,
        &preview,
        &BTreeMap::new(),
        &root.path().join("before.obs.json"),
    )
    .unwrap();
    assert!(!report.complete && !report.outcome_unknown);
    assert!(report.verified_inputs.is_empty());
    assert_eq!(report.completed_requests, 7);
}

#[test]
fn unavailable_device_is_rechecked_immediately_before_the_binding_write() {
    let mut fixture = Fixture::new();
    let archive = Arc::new(fixture.changed_archive());
    let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let beforeimage = root.path().join("before.obs.json");
    fixture.lose_device_before_write = Some(beforeimage.clone());
    let report = restore(&mut fixture, &preview, &BTreeMap::new(), &beforeimage).unwrap();
    assert!(!report.complete && !report.outcome_unknown);
    assert_eq!(report.completed_requests, 0);
    assert!(fixture.setters().is_empty());
    assert_eq!(
        fixture.inputs[0].device.as_ref().unwrap().value,
        "old-device"
    );
    assert!(read_archive(&beforeimage).is_ok());
}

#[test]
fn orphan_or_disabled_device_readback_cannot_count_as_successful_relinking() {
    for removed in [true, false] {
        let mut fixture = Fixture::new();
        let archive = Arc::new(fixture.changed_archive());
        let preview = inspect(&mut fixture, archive, &Mixes::new()).unwrap();
        fixture.lose_device_after_set = Some(removed);
        let root = tempfile::tempdir().unwrap();
        let beforeimage = root.path().join("before.obs.json");
        let report = restore(&mut fixture, &preview, &BTreeMap::new(), &beforeimage).unwrap();
        assert!(!report.complete && !report.outcome_unknown);
        assert_eq!(report.completed_requests, 7);
        assert_eq!(fixture.setters().len(), 7);
        assert!(
            !report
                .verified_inputs
                .iter()
                .any(|name| name == "Microphone")
        );
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.contains("no longer available"))
        );
        // OBS can retain and acknowledge this ID even after the underlying
        // device has vanished; its stored settings alone are insufficient.
        assert_eq!(
            fixture.inputs[0].device.as_ref().unwrap().value,
            "new-device"
        );
        assert!(read_archive(&beforeimage).is_ok());
    }
}

#[test]
fn archive_io_never_overwrites_or_follows_selected_special_files() {
    use std::os::unix::fs::symlink;
    let mut fixture = Fixture::new();
    let archive = capture(&mut fixture).unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("saved.obs.json");
    write_archive(&path, &archive).unwrap();
    let original = std::fs::read(&path).unwrap();
    assert!(write_archive(&path, &archive).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let link = root.path().join("link.obs.json");
    symlink(&path, &link).unwrap();
    assert!(read_archive(&link).is_err() && write_archive(&link, &archive).is_err());
    assert!(read_archive(root.path()).is_err());
    assert!(
        write_archive(
            &root.path().join(".openwave-restore-pending.json"),
            &archive
        )
        .is_err()
    );
    assert!(std::fs::read_dir(root.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".obs-audio-backup-")
    }));
}
