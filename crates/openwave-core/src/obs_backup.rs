//! Portable OBS audio state. An archive is data, never permission to modify OBS.
//!
//! Source settings are deliberately typed: arbitrary plugin settings, browser
//! URLs and authentication material are not part of this audio archive.
use crate::{
    model::{ErrorCode, MixId, Mixes, OperationError, Result},
    routing::mix_capture_name,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const SCHEMA: u32 = 1;
pub const MAX_ARCHIVE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_INPUTS: usize = 1024;
pub const MAX_DEVICE_CHOICES: usize = 1024;
pub const MAX_NAME_BYTES: usize = 1024;
pub const MAX_DEVICE_VALUE_BYTES: usize = 4096;

/// OBS 28/obs-websocket 5.0 does not supply input UUIDs. Keep both identity
/// forms, so a caller can use UUIDs when supported and preview names otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObsAudioArchive {
    pub schema: u32,
    pub created_unix_seconds: u64,
    pub obs_version: String,
    pub websocket_version: String,
    pub platform: String,
    pub scene_collection: String,
    pub inputs: Vec<ObsAudioInput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObsAudioInput {
    pub name: String,
    pub uuid: Option<String>,
    pub kind: String,
    pub muted: bool,
    /// OBS's linear multiplier, not OpenWave's normalized volume coordinate.
    pub volume_mul: f64,
    /// Array index 0 corresponds to OBS track 1; all six states are explicit.
    pub tracks: [bool; 6],
    pub balance: f64,
    pub sync_offset_ms: i64,
    pub monitor_type: MonitorType,
    pub device: Option<DeviceBinding>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonitorType {
    #[default]
    #[serde(rename = "OBS_MONITORING_TYPE_NONE")]
    None,
    #[serde(rename = "OBS_MONITORING_TYPE_MONITOR_ONLY")]
    MonitorOnly,
    #[serde(rename = "OBS_MONITORING_TYPE_MONITOR_AND_OUTPUT")]
    MonitorAndOutput,
}
impl MonitorType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "OBS_MONITORING_TYPE_NONE",
            Self::MonitorOnly => "OBS_MONITORING_TYPE_MONITOR_ONLY",
            Self::MonitorAndOutput => "OBS_MONITORING_TYPE_MONITOR_AND_OUTPUT",
        }
    }
}

/// Only known device capture plugins have a writable device binding. A human
/// label is informational; matching always uses the actual OBS property value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceBinding {
    pub value: String,
    pub label: Option<String>,
    pub openwave_mix: Option<MixId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceChoice {
    pub value: String,
    pub label: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceResolution {
    Available(String),
    OpenWaveMix(String),
    NeedsSelection,
}

impl ObsAudioArchive {
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Unsupported OBS audio backup schema",
            ));
        }
        text(&self.obs_version, 256, false, "OBS version")?;
        text(&self.websocket_version, 256, false, "WebSocket version")?;
        text(&self.platform, 128, false, "OBS platform")?;
        text(
            &self.scene_collection,
            MAX_NAME_BYTES,
            false,
            "scene collection",
        )?;
        if self.inputs.len() > MAX_INPUTS {
            return Err(OperationError::invalid(
                "OBS audio backup has too many inputs",
            ));
        }
        let mut names = BTreeSet::new();
        let mut uuids = BTreeSet::new();
        for input in &self.inputs {
            input.validate()?;
            if !names.insert(&input.name) {
                return Err(OperationError::invalid(
                    "Duplicate OBS input name in backup",
                ));
            }
            if let Some(uuid) = &input.uuid
                && !uuids.insert(uuid)
            {
                return Err(OperationError::invalid(
                    "Duplicate OBS input UUID in backup",
                ));
            }
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(OperationError::invalid("OBS audio backup exceeds 8 MiB"));
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(OperationError::invalid("OBS audio backup exceeds 8 MiB"));
        }
        let archive: Self = serde_json::from_slice(bytes)?;
        archive.validate()?;
        Ok(archive)
    }
}

impl ObsAudioInput {
    pub fn validate(&self) -> Result<()> {
        text(&self.name, MAX_NAME_BYTES, false, "input name")?;
        text(&self.kind, 256, false, "input kind")?;
        if let Some(uuid) = &self.uuid {
            text(uuid, 128, false, "input UUID")?;
        }
        // These are the obs-websocket setter bounds, including silence, gain
        // above unity, and OBS's supported negative synchronization offset.
        if !self.volume_mul.is_finite() || !(0.0..=20.0).contains(&self.volume_mul) {
            return Err(OperationError::invalid(
                "OBS input volume must be between 0 and 20",
            ));
        }
        if !self.balance.is_finite() || !(0.0..=1.0).contains(&self.balance) {
            return Err(OperationError::invalid(
                "OBS audio balance must be between 0 and 1",
            ));
        }
        if !(-950..=20_000).contains(&self.sync_offset_ms) {
            return Err(OperationError::invalid(
                "OBS sync offset must be between -950 and 20000 ms",
            ));
        }
        if let Some(device) = &self.device {
            if !is_device_kind(&self.kind) {
                return Err(OperationError::invalid(
                    "Unsupported OBS input device binding",
                ));
            }
            device.validate()?;
        }
        Ok(())
    }
}

impl DeviceBinding {
    pub fn validate(&self) -> Result<()> {
        text(&self.value, MAX_DEVICE_VALUE_BYTES, false, "device value")?;
        if let Some(label) = &self.label {
            text(label, MAX_NAME_BYTES, true, "device label")?;
        }
        Ok(())
    }
}

pub fn is_device_kind(kind: &str) -> bool {
    matches!(kind, "pulse_input_capture" | "pulse_output_capture")
}

/// Preserve an available saved value first. Only an explicit saved OpenWave mix
/// identity can supply an automatic replacement, and only if OBS advertises its
/// exact current value as enabled. Missing/renamed devices otherwise need a
/// user's explicit selection. Input capture excludes sink monitors in OBS.
pub fn resolve_device(
    kind: &str,
    binding: &DeviceBinding,
    choices: &[DeviceChoice],
    mixes: &Mixes,
) -> Result<DeviceResolution> {
    binding.validate()?;
    validate_choices(choices)?;
    if !is_device_kind(kind) {
        return Err(OperationError::invalid(
            "Unsupported OBS input device binding",
        ));
    }
    if enabled(&binding.value, choices) {
        return Ok(DeviceResolution::Available(binding.value.clone()));
    }
    if let Some(id) = &binding.openwave_mix
        && let Some(mix) = mixes.get(id)
    {
        let candidate = match kind {
            "pulse_input_capture" => mix_capture_name(id),
            "pulse_output_capture" => format!("{}.monitor", mix.sink),
            _ => unreachable!("device kind validated above"),
        };
        if enabled(&candidate, choices) {
            return Ok(DeviceResolution::OpenWaveMix(candidate));
        }
    }
    Ok(DeviceResolution::NeedsSelection)
}

pub fn select_device(value: &str, choices: &[DeviceChoice]) -> Result<String> {
    text(value, MAX_DEVICE_VALUE_BYTES, false, "device value")?;
    validate_choices(choices)?;
    if !enabled(value, choices) {
        return Err(OperationError::unavailable(
            "Selected OBS device is not available",
        ));
    }
    Ok(value.to_owned())
}

fn enabled(value: &str, choices: &[DeviceChoice]) -> bool {
    choices
        .iter()
        .any(|choice| choice.enabled && choice.value == value)
}

fn validate_choices(choices: &[DeviceChoice]) -> Result<()> {
    if choices.len() > MAX_DEVICE_CHOICES {
        return Err(OperationError::invalid(
            "OBS returned too many device choices",
        ));
    }
    for choice in choices {
        text(
            &choice.value,
            MAX_DEVICE_VALUE_BYTES,
            !choice.enabled,
            "device choice",
        )?;
        text(&choice.label, MAX_NAME_BYTES, true, "device label")?;
    }
    Ok(())
}

fn text(value: &str, limit: usize, empty_allowed: bool, field: &str) -> Result<()> {
    if (!empty_allowed && value.is_empty())
        || value.len() > limit
        || value.chars().any(char::is_control)
    {
        return Err(OperationError::invalid(format!(
            "Invalid or oversized OBS {field}"
        )));
    }
    Ok(())
}
