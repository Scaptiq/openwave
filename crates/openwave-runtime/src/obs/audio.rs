//! OBS audio snapshots and explicitly approved, verified restoration.
//!
//! The caller owns the connection and runs these functions on its own worker.
//! OBS has no compare-and-set/rollback transaction: successful setters are never
//! retried after a lost response, and an incomplete operation keeps its durable
//! before-image and reports partial or unknown state.
use super::client::{ObsError, ObsRequest};
use openwave_core::{
    model::{ErrorCode, Mixes, OperationError, Result},
    obs_backup::{
        DeviceBinding, DeviceChoice, DeviceResolution, MAX_ARCHIVE_BYTES, MAX_DEVICE_CHOICES,
        MAX_INPUTS, MonitorType, ObsAudioArchive, ObsAudioInput, SCHEMA, resolve_device,
        select_device,
    },
    routing::mix_capture_name,
};
use rustix::fs::{
    AtFlags, Mode, OFlags, RenameFlags, open, openat, renameat_with, statat, unlinkat,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const READ_REQUESTS: &[&str] = &[
    "GetVersion",
    "GetSceneCollectionList",
    "GetInputList",
    "GetInputSettings",
    "GetInputDefaultSettings",
    "GetInputVolume",
    "GetInputMute",
    "GetInputAudioTracks",
    "GetInputAudioBalance",
    "GetInputAudioSyncOffset",
    "GetInputAudioMonitorType",
    "GetInputPropertiesListPropertyItems",
];
const WRITE_REQUESTS: &[&str] = &[
    "SetInputSettings",
    "SetInputVolume",
    "SetInputMute",
    "SetInputAudioTracks",
    "SetInputAudioBalance",
    "SetInputAudioSyncOffset",
    "SetInputAudioMonitorType",
];

#[derive(Debug, Clone)]
pub struct RestoreInput {
    /// Archive name; also the key in the explicit device-mapping map.
    pub name: String,
    pub current_name: Option<String>,
    pub devices: Vec<DeviceChoice>,
    pub suggested_device: Option<String>,
    pub issue: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RestorePreview {
    pub archive: Arc<ObsAudioArchive>,
    pub before: ObsAudioArchive,
    pub inputs: Vec<RestoreInput>,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub complete: bool,
    pub verified_inputs: Vec<String>,
    pub completed_requests: usize,
    pub issues: Vec<String>,
    pub outcome_unknown: bool,
    pub beforeimage: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    name: String,
    uuid: Option<String>,
    kind: String,
}
impl Identity {
    fn parameters(&self) -> Value {
        match &self.uuid {
            Some(uuid) => json!({"inputUuid": uuid}),
            None => json!({"inputName": self.name}),
        }
    }
    fn from_input(input: &ObsAudioInput) -> Self {
        Self {
            name: input.name.clone(),
            uuid: input.uuid.clone(),
            kind: input.kind.clone(),
        }
    }
}

fn malformed(field: &str) -> OperationError {
    OperationError::invalid(format!("OBS returned invalid {field}"))
}
fn stale() -> OperationError {
    OperationError::new(
        ErrorCode::Busy,
        "OBS audio changed after the preview; inspect the backup again",
    )
}
fn text(value: &Value, field: &str) -> Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| malformed(field))
}
fn request<C: ObsRequest + ?Sized>(client: &mut C, kind: &str, data: Value) -> Result<Value> {
    client.check()?;
    client.request(kind, data).map_err(OperationError::from)
}
fn ensure_requests(version: &Value, requested: &[&str]) -> Result<()> {
    let available = version["availableRequests"]
        .as_array()
        .ok_or_else(|| malformed("capability list"))?;
    if available.len() > 4096 || available.iter().any(|entry| entry.as_str().is_none()) {
        return Err(malformed("capability list"));
    }
    for kind in requested {
        if !available.iter().any(|entry| entry.as_str() == Some(kind)) {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                format!("OBS does not support {kind}"),
            ));
        }
    }
    Ok(())
}
fn identities<C: ObsRequest + ?Sized>(client: &mut C) -> Result<Vec<Identity>> {
    let response = request(client, "GetInputList", json!({}))?;
    let entries = response["inputs"]
        .as_array()
        .ok_or_else(|| malformed("input list"))?;
    if entries.len() > MAX_INPUTS {
        return Err(OperationError::invalid(
            "OBS has too many inputs for an audio backup",
        ));
    }
    let mut names = BTreeSet::new();
    let mut uuids = BTreeSet::new();
    let mut result = Vec::new();
    for entry in entries {
        let name = text(entry, "inputName")?;
        let kind = text(entry, "inputKind")?;
        let uuid = match entry.get("inputUuid") {
            None => None,
            Some(Value::String(uuid)) if !uuid.is_empty() => Some(uuid.clone()),
            _ => return Err(malformed("input UUID")),
        };
        if name.is_empty()
            || kind.is_empty()
            || name.len() > 1024
            || kind.len() > 1024
            || !names.insert(name.clone())
            || uuid.as_ref().is_some_and(|id| !uuids.insert(id.clone()))
        {
            return Err(malformed("input identity"));
        }
        result.push(Identity { name, kind, uuid });
    }
    result.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(result)
}
fn is_pulse(kind: &str) -> bool {
    matches!(kind, "pulse_input_capture" | "pulse_output_capture")
}

fn device_choices<C: ObsRequest + ?Sized>(
    client: &mut C,
    input: &Identity,
) -> Result<Vec<DeviceChoice>> {
    let mut parameters = input.parameters();
    parameters["propertyName"] = json!("device_id");
    let response = request(client, "GetInputPropertiesListPropertyItems", parameters)?;
    let items = response["propertyItems"]
        .as_array()
        .ok_or_else(|| malformed("audio-device choices"))?;
    if items.len() > MAX_DEVICE_CHOICES {
        return Err(malformed("audio-device choices"));
    }
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for item in items {
        let value = text(item, "itemValue")?;
        let label = text(item, "itemName")?;
        let enabled = item["itemEnabled"]
            .as_bool()
            .ok_or_else(|| malformed("audio-device availability"))?;
        if value.is_empty()
            || value.len() > 4096
            || label.len() > 1024
            || !seen.insert(value.clone())
        {
            return Err(malformed("audio-device choice identity"));
        }
        result.push(DeviceChoice {
            value,
            label,
            enabled,
        });
    }
    Ok(result)
}

fn read_input<C: ObsRequest + ?Sized>(
    client: &mut C,
    input: &Identity,
) -> Result<Option<ObsAudioInput>> {
    client.check()?;
    // The upstream GetInputVolume implementation returns 604 specifically when
    // the acquired input lacks OBS_SOURCE_AUDIO. Other failures are not absence.
    let volume = match client.request("GetInputVolume", input.parameters()) {
        Ok(volume) => volume,
        Err(error) if error.status == Some(604) && !error.outcome_unknown => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let muted = request(client, "GetInputMute", input.parameters())?["inputMuted"]
        .as_bool()
        .ok_or_else(|| malformed("input mute"))?;
    let tracks = request(client, "GetInputAudioTracks", input.parameters())?;
    let track_object = tracks["inputAudioTracks"]
        .as_object()
        .ok_or_else(|| malformed("input tracks"))?;
    if track_object.len() != 6 {
        return Err(malformed("input tracks"));
    }
    let mut audio_tracks = [false; 6];
    for (index, enabled) in audio_tracks.iter_mut().enumerate() {
        *enabled = track_object
            .get(&(index + 1).to_string())
            .and_then(Value::as_bool)
            .ok_or_else(|| malformed("input tracks"))?;
    }
    let balance = request(client, "GetInputAudioBalance", input.parameters())?["inputAudioBalance"]
        .as_f64()
        .ok_or_else(|| malformed("input audio balance"))?;
    let sync_offset_ms =
        request(client, "GetInputAudioSyncOffset", input.parameters())?["inputAudioSyncOffset"]
            .as_i64()
            .ok_or_else(|| malformed("input sync offset"))?;
    let monitor_type: MonitorType = serde_json::from_value(
        request(client, "GetInputAudioMonitorType", input.parameters())?["monitorType"].clone(),
    )
    .map_err(|_| malformed("input monitor type"))?;
    let device = if is_pulse(&input.kind) {
        let settings = request(client, "GetInputSettings", input.parameters())?;
        if text(&settings, "inputKind")? != input.kind || !settings["inputSettings"].is_object() {
            return Err(stale());
        }
        let device = match settings["inputSettings"].get("device_id") {
            Some(value) => value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| malformed("device_id"))?,
            None => {
                let defaults = request(
                    client,
                    "GetInputDefaultSettings",
                    json!({"inputKind": input.kind}),
                )?;
                text(&defaults["defaultInputSettings"], "device_id")?
            }
        };
        let label = device_choices(client, input)?
            .into_iter()
            .find(|item| item.value == device)
            .map(|item| item.label);
        Some(DeviceBinding {
            value: device,
            label,
            openwave_mix: None,
        })
    } else {
        None
    };
    let result = ObsAudioInput {
        name: input.name.clone(),
        uuid: input.uuid.clone(),
        kind: input.kind.clone(),
        muted,
        volume_mul: volume["inputVolumeMul"]
            .as_f64()
            .ok_or_else(|| malformed("input volume"))?,
        tracks: audio_tracks,
        balance,
        sync_offset_ms,
        monitor_type,
        device,
    };
    result.validate()?;
    Ok(Some(result))
}

fn capture_once<C: ObsRequest + ?Sized>(
    client: &mut C,
    deadline: Instant,
) -> Result<ObsAudioArchive> {
    let version = request(client, "GetVersion", json!({}))?;
    ensure_requests(&version, READ_REQUESTS)?;
    let collection = request(client, "GetSceneCollectionList", json!({}))?;
    let mut inputs = Vec::new();
    for identity in identities(client)? {
        if Instant::now() >= deadline {
            return Err(OperationError::unavailable(
                "OBS audio snapshot exceeded its time budget",
            ));
        }
        if let Some(input) = read_input(client, &identity)? {
            inputs.push(input);
        }
    }
    let result = ObsAudioArchive {
        schema: SCHEMA,
        created_unix_seconds: 0,
        obs_version: text(&version, "obsVersion")?,
        websocket_version: text(&version, "obsWebSocketVersion")?,
        platform: text(&version, "platform")?,
        scene_collection: text(&collection, "currentSceneCollectionName")?,
        inputs,
    };
    result.validate()?;
    Ok(result)
}

/// Require two consistent reads instead of storing a mixture of two user edits.
pub fn capture<C: ObsRequest + ?Sized>(client: &mut C) -> Result<ObsAudioArchive> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let first = capture_once(client, deadline)?;
    let mut second = capture_once(client, deadline)?;
    if !same_audio(&first, &second) {
        return Err(stale());
    }
    second.created_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| OperationError::invalid("System clock is before the Unix epoch"))?
        .as_secs();
    Ok(second)
}

/// Record stable mix identity only from the actual published binding namespace.
pub fn bind_mixes(archive: &mut ObsAudioArchive, mixes: &Mixes) {
    for input in &mut archive.inputs {
        let Some(device) = input.device.as_mut() else {
            continue;
        };
        let matching: Vec<_> = mixes
            .iter()
            .filter(|(id, mix)| {
                let value = if input.kind == "pulse_input_capture" {
                    mix_capture_name(id)
                } else {
                    format!("{}.monitor", mix.sink)
                };
                value == device.value
            })
            .map(|(id, _)| id.clone())
            .collect();
        device.openwave_mix = (matching.len() == 1).then(|| matching[0].clone());
    }
}

fn same_input(left: &ObsAudioInput, right: &ObsAudioInput) -> bool {
    left.name == right.name
        && left.uuid == right.uuid
        && left.kind == right.kind
        && left.muted == right.muted
        && left.volume_mul as f32 == right.volume_mul as f32
        && left.balance as f32 == right.balance as f32
        && left.tracks == right.tracks
        && left.sync_offset_ms == right.sync_offset_ms
        && left.monitor_type == right.monitor_type
        && left.device.as_ref().map(|device| &device.value)
            == right.device.as_ref().map(|device| &device.value)
}
fn same_audio(left: &ObsAudioArchive, right: &ObsAudioArchive) -> bool {
    left.scene_collection == right.scene_collection
        && left.platform == right.platform
        && left.obs_version == right.obs_version
        && left.websocket_version == right.websocket_version
        && left.inputs.len() == right.inputs.len()
        && left
            .inputs
            .iter()
            .zip(&right.inputs)
            .all(|(a, b)| same_input(a, b))
}
fn match_input<'a>(target: &ObsAudioInput, live: &'a ObsAudioArchive) -> Option<&'a ObsAudioInput> {
    if let Some(uuid) = &target.uuid
        && let Some(input) = live
            .inputs
            .iter()
            .find(|input| input.uuid.as_ref() == Some(uuid))
    {
        return (input.kind == target.kind).then_some(input);
    }
    live.inputs.iter().find(|input| {
        input.name == target.name
            && input.kind == target.kind
            && match (&target.uuid, &input.uuid) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    })
}

pub fn inspect<C: ObsRequest + ?Sized>(
    client: &mut C,
    archive: Arc<ObsAudioArchive>,
    mixes: &Mixes,
) -> Result<RestorePreview> {
    archive.validate()?;
    let version = request(client, "GetVersion", json!({}))?;
    ensure_requests(&version, WRITE_REQUESTS)?;
    let before = capture(client)?;
    let mut inputs = Vec::new();
    for target in &archive.inputs {
        let current = match_input(target, &before);
        let mut row = RestoreInput {
            name: target.name.clone(),
            current_name: current.map(|input| input.name.clone()),
            devices: Vec::new(),
            suggested_device: None,
            issue: None,
        };
        // GetVersion.platform is Qt's product type (for example ubuntu/arch),
        // so provenance alone is not an audio compatibility restriction.
        row.issue = if archive.scene_collection != before.scene_collection {
            Some("The backup belongs to a different OBS scene collection".into())
        } else if current.is_none() {
            Some("The saved input is missing, replaced, or has changed kind".into())
        } else {
            None
        };
        if row.issue.is_none()
            && let (Some(device), Some(current)) = (&target.device, current)
        {
            row.devices = device_choices(client, &Identity::from_input(current))?;
            row.suggested_device = match resolve_device(&target.kind, device, &row.devices, mixes)?
            {
                DeviceResolution::Available(value) | DeviceResolution::OpenWaveMix(value) => {
                    Some(value)
                }
                DeviceResolution::NeedsSelection => None,
            };
        }
        inputs.push(row);
    }
    Ok(RestorePreview {
        archive,
        before,
        inputs,
    })
}

fn desired_inputs<C: ObsRequest + ?Sized>(
    client: &mut C,
    preview: &RestorePreview,
    mappings: &BTreeMap<String, String>,
) -> Result<Vec<(ObsAudioInput, ObsAudioInput)>> {
    if mappings.keys().any(|name| {
        !preview
            .archive
            .inputs
            .iter()
            .any(|input| &input.name == name && input.device.is_some())
    }) {
        return Err(OperationError::invalid(
            "An OBS device mapping names an unrelated input",
        ));
    }
    let mut result = Vec::new();
    for target in &preview.archive.inputs {
        let row = preview
            .inputs
            .iter()
            .find(|row| row.name == target.name)
            .ok_or_else(stale)?;
        if let Some(issue) = &row.issue {
            return Err(OperationError::new(ErrorCode::Identity, issue.clone()));
        }
        let current = match_input(target, &preview.before)
            .ok_or_else(stale)?
            .clone();
        let mut desired = target.clone();
        desired.name = current.name.clone();
        desired.uuid = current.uuid.clone();
        if let Some(device) = desired.device.as_mut() {
            let selected = mappings
                .get(&target.name)
                .or(row.suggested_device.as_ref())
                .ok_or_else(|| {
                    OperationError::invalid(format!(
                        "Select an available OBS device for {}",
                        target.name
                    ))
                })?;
            // Validate against both the approved list and a fresh list. A newly
            // appeared value cannot become implicit authorization.
            select_device(selected, &row.devices)?;
            select_device(
                selected,
                &device_choices(client, &Identity::from_input(&current))?,
            )?;
            device.value = selected.clone();
        } else {
            desired.device = current.device.clone();
        }
        desired.validate()?;
        result.push((current, desired));
    }
    Ok(result)
}

fn changes(
    before: &ObsAudioInput,
    desired: &ObsAudioInput,
) -> Vec<(&'static str, &'static str, Value)> {
    let mut result = Vec::new();
    if before.device.as_ref().map(|v| &v.value) != desired.device.as_ref().map(|v| &v.value) {
        if let Some(device) = &desired.device {
            result.push((
                "SetInputSettings",
                "inputSettings",
                json!({"device_id":device.value}),
            ));
        }
    }
    if before.volume_mul as f32 != desired.volume_mul as f32 {
        result.push((
            "SetInputVolume",
            "inputVolumeMul",
            json!(desired.volume_mul),
        ));
    }
    if before.tracks != desired.tracks {
        let tracks: Map<_, _> = desired
            .tracks
            .iter()
            .enumerate()
            .map(|(index, enabled)| ((index + 1).to_string(), json!(enabled)))
            .collect();
        result.push((
            "SetInputAudioTracks",
            "inputAudioTracks",
            Value::Object(tracks),
        ));
    }
    if before.balance as f32 != desired.balance as f32 {
        result.push((
            "SetInputAudioBalance",
            "inputAudioBalance",
            json!(desired.balance),
        ));
    }
    if before.sync_offset_ms != desired.sync_offset_ms {
        result.push((
            "SetInputAudioSyncOffset",
            "inputAudioSyncOffset",
            json!(desired.sync_offset_ms),
        ));
    }
    if before.monitor_type != desired.monitor_type {
        result.push((
            "SetInputAudioMonitorType",
            "monitorType",
            json!(desired.monitor_type.as_str()),
        ));
    }
    if before.muted != desired.muted {
        result.push(("SetInputMute", "inputMuted", json!(desired.muted)));
    }
    result
}

fn fence_input<C: ObsRequest + ?Sized>(
    client: &mut C,
    identity: &Identity,
    collection: &str,
) -> Result<()> {
    let observed = request(client, "GetSceneCollectionList", json!({}))?;
    if text(&observed, "currentSceneCollectionName")? != collection
        || !identities(client)?
            .iter()
            .any(|candidate| candidate == identity)
    {
        return Err(stale());
    }
    Ok(())
}

pub fn restore<C: ObsRequest + ?Sized>(
    client: &mut C,
    preview: &RestorePreview,
    mappings: &BTreeMap<String, String>,
    beforeimage: &Path,
) -> Result<RestoreReport> {
    preview.archive.validate()?;
    preview.before.validate()?;
    let current = capture(client)?;
    if !same_audio(&preview.before, &current) {
        return Err(stale());
    }
    let desired = desired_inputs(client, preview, mappings)?;
    let required_devices: Vec<_> = desired
        .iter()
        .filter_map(|(before, desired)| {
            desired
                .device
                .as_ref()
                .map(|device| (Identity::from_input(before), device.value.clone()))
        })
        .collect();
    let mut expected = current.clone();
    for (before, desired) in &desired {
        let entry = expected
            .inputs
            .iter_mut()
            .find(|input| input.name == before.name && input.uuid == before.uuid)
            .ok_or_else(stale)?;
        *entry = desired.clone();
    }
    client.check()?;
    write_archive(beforeimage, &current)?;
    // Filesystem sync can be slow; OBS may have changed while it was in flight.
    if !same_audio(&current, &capture(client)?) {
        return Err(stale());
    }
    let mut report = RestoreReport {
        complete: false,
        verified_inputs: Vec::new(),
        completed_requests: 0,
        issues: Vec::new(),
        outcome_unknown: false,
        beforeimage: beforeimage.to_owned(),
    };
    for (before, desired) in desired {
        let identity = Identity::from_input(&before);
        let operation = (|| -> std::result::Result<(), ObsError> {
            client.check()?;
            let collection = request(client, "GetSceneCollectionList", json!({}))?;
            if text(&collection, "currentSceneCollectionName")? != current.scene_collection {
                return Err(stale().into());
            }
            let live_identity = identities(client)?
                .into_iter()
                .find(|candidate| candidate == &identity)
                .ok_or_else(stale)?;
            let live = read_input(client, &live_identity)?.ok_or_else(stale)?;
            if !same_input(&before, &live) {
                return Err(stale().into());
            }
            if let Some(device) = &desired.device {
                select_device(&device.value, &device_choices(client, &identity)?)?;
            }
            for (kind, key, value) in changes(&before, &desired) {
                client.check()?;
                // Narrow every mutation to the approved collection and live
                // incarnation. OBS cannot make this check and setter atomic.
                fence_input(client, &identity, &current.scene_collection)?;
                let mut parameters = identity.parameters();
                parameters[key] = value;
                if kind == "SetInputSettings" {
                    // A valid value in the preview can disappear while the
                    // before-image is synced or earlier requests are handled.
                    // OBS accepts orphan IDs, so reread its live choices as
                    // close to this binding write as the protocol permits.
                    let device = desired.device.as_ref().ok_or_else(stale)?;
                    select_device(&device.value, &device_choices(client, &identity)?)?;
                    parameters["overlay"] = json!(true);
                }
                client.request(kind, parameters)?;
                report.completed_requests += 1;
            }
            // Once setters have completed, failure to obtain their readback is
            // unknown verification state. The public capture helper returns a
            // core error, so preserve that uncertainty explicitly here rather
            // than accidentally presenting a transport loss as a known result.
            let after = read_input(client, &identity)
                .map_err(|error| ObsError {
                    error,
                    status: None,
                    outcome_unknown: true,
                })?
                .ok_or_else(stale)?;
            if !same_input(&desired, &after) {
                return Err(OperationError::unavailable(
                    "OBS did not retain the approved audio settings",
                )
                .into());
            }
            Ok(())
        })();
        if let Err(error) = operation {
            report.outcome_unknown = error.outcome_unknown;
            report
                .issues
                .push(format!("{}: {}", before.name, error.error.message));
            return Ok(report);
        }
        report.verified_inputs.push(before.name);
    }
    match capture(client) {
        Ok(final_state) if same_audio(&expected, &final_state) => {}
        Ok(_) => {
            report.verified_inputs.clear();
            report
                .issues
                .push("OBS audio changed again before final restore verification completed".into());
            return Ok(report);
        }
        Err(error) => {
            report.outcome_unknown = report.completed_requests > 0;
            report.issues.push(format!(
                "Final OBS audio verification failed: {}",
                error.message
            ));
            return Ok(report);
        }
    }
    // Audio capture deliberately records orphaned bindings too. Equality of
    // the stored ID therefore cannot prove that its device is still enabled.
    // Check availability again after the final audio readback; OBS provides no
    // atomic reservation against a subsequent physical disconnect.
    for (identity, value) in required_devices {
        let choices = match device_choices(client, &identity) {
            Ok(choices) => choices,
            Err(error) => {
                report.verified_inputs.retain(|name| name != &identity.name);
                report.outcome_unknown = report.completed_requests > 0;
                report.issues.push(format!(
                    "{}: final OBS device verification failed: {}",
                    identity.name, error.message
                ));
                return Ok(report);
            }
        };
        if let Err(error) = select_device(&value, &choices) {
            report.verified_inputs.retain(|name| name != &identity.name);
            report.issues.push(format!(
                "{}: restored OBS device is no longer available: {}",
                identity.name, error.message
            ));
            return Ok(report);
        }
    }
    report.complete = true;
    Ok(report)
}

/// Bounded, no-follow archive reads; this format is independent of local config.
pub fn read_archive(path: &Path) -> Result<ObsAudioArchive> {
    let mut file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?,
    );
    let before = file.metadata()?;
    if !before.is_file() || before.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(OperationError::invalid(
            "Select a regular OBS audio backup smaller than 8 MiB",
        ));
    }
    let mut bytes = Vec::new();
    Read::take(&mut file, MAX_ARCHIVE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
        || bytes.len() as u64 != before.len()
    {
        return Err(OperationError::unavailable(
            "OBS backup changed while it was being read",
        ));
    }
    ObsAudioArchive::decode(&bytes)
}

/// New files only, private permissions and durable, directory-FD publication.
pub fn write_archive(destination: &Path, archive: &ObsAudioArchive) -> Result<()> {
    let bytes = archive.encode()?;
    let name = destination
        .file_name()
        .ok_or_else(|| OperationError::invalid("OBS backup needs a filename"))?;
    if name.to_str().is_some_and(|name| {
        name.starts_with(".openwave-")
            || openwave_core::backup::CONFIG_FILES.contains(&name)
            || name == openwave_core::backup::SOUNDBOARD_FILE
    }) {
        return Err(OperationError::invalid(
            "An OBS backup cannot use an application control filename",
        ));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| OperationError::invalid("OBS backup needs a destination directory"))?;
    let parent_path = std::fs::canonicalize(parent)?;
    let parent = File::from(
        open(
            &parent_path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?,
    );
    let temporary = format!(".obs-audio-backup-{}", uuid::Uuid::new_v4().simple());
    let result = (|| -> Result<()> {
        let mut file = File::from(
            openat(
                &parent,
                temporary.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(std::io::Error::from)?,
        );
        file.write_all(&bytes)?;
        file.sync_all()?;
        let held = file.metadata()?;
        let named = statat(&parent, temporary.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(std::io::Error::from)?;
        if held.dev() != named.st_dev || held.ino() != named.st_ino {
            return Err(OperationError::unavailable(
                "OBS backup staging file changed",
            ));
        }
        renameat_with(
            &parent,
            temporary.as_str(),
            &parent,
            name,
            RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)?;
        let published =
            statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(std::io::Error::from)?;
        if held.dev() != published.st_dev || held.ino() != published.st_ino {
            return Err(OperationError::unavailable(
                "OBS backup destination changed",
            ));
        }
        parent.sync_all()?;
        Ok(())
    })();
    let _ = unlinkat(&parent, temporary.as_str(), AtFlags::empty());
    result
}

#[cfg(test)]
mod tests;
