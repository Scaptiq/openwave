//! Plugin configuration shared with worker IPC without importing a plugin ABI.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

pub mod live;

/// Maximum encoded size of an offline or live VST3 chain request.
pub const CHAIN_REQUEST_LIMIT: usize = 32 * 1024 * 1024;

/// UI-facing projection of the versioned probe protocol; no VST3 ABI dependency.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PluginClass {
    pub name: String,
    pub category: String,
    pub class_id: String,
}
#[derive(Deserialize)]
struct ProbeDetails {
    classes: Vec<PluginClass>,
}
#[derive(Deserialize)]
struct ProbeEnvelope {
    schema: u32,
    module: PathBuf,
    details: ProbeDetails,
}

/// Accept only audio classes from the exact canonical module we requested.
/// Successful inspection is not proof of compatible buses or live processing.
pub fn decode_inspection(bytes: &[u8], module: &std::path::Path) -> Result<Vec<PluginClass>> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(OperationError::invalid(
            "Plugin inspection report is too large",
        ));
    }
    let report: ProbeEnvelope = serde_json::from_slice(bytes)?;
    if report.schema != 1 || report.module != module || !module.is_absolute() {
        return Err(OperationError::invalid(
            "Plugin inspection identity mismatch",
        ));
    }
    if report.details.classes.len() > 1024 {
        return Err(OperationError::invalid("Plugin exports too many classes"));
    }
    let mut ids = HashSet::new();
    let mut classes = Vec::new();
    for mut class in report.details.classes {
        if class.category != "Audio Module Class" {
            continue;
        }
        class.class_id.make_ascii_uppercase();
        if class.name.trim().is_empty()
            || class.name.len() > 1024
            || class.name.contains('\0')
            || class.class_id.len() != 32
            || !class.class_id.bytes().all(|b| b.is_ascii_hexdigit())
            || !ids.insert(class.class_id.clone())
        {
            return Err(OperationError::invalid("Invalid or duplicate plugin class"));
        }
        classes.push(class);
    }
    if classes.is_empty() {
        return Err(OperationError::invalid(
            "Module contains no audio plugin classes",
        ));
    }
    Ok(classes)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginState {
    pub uid: String,
    pub plugin_name: String,
    pub state: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginParameter {
    pub id: u32,
    pub name: String,
    pub value: f64,
    pub default: f64,
    pub unit: String,
    pub step_count: u32,
    pub read_only: bool,
    /// The plugin controller's own display string, if it supports formatting.
    pub display: Option<String>,
    /// Controller-formatted labels for small discrete ranges; otherwise empty.
    pub choices: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParameterReport {
    pub schema: u32,
    pub module: PathBuf,
    pub class_id: String,
    pub parameters: Vec<PluginParameter>,
}

impl ParameterReport {
    pub fn decode(bytes: &[u8], entry: &PluginEntry) -> Result<Self> {
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(OperationError::invalid(
                "Plugin parameter report is too large",
            ));
        }
        let report: Self = serde_json::from_slice(bytes)?;
        report.validate(entry)?;
        Ok(report)
    }
    pub fn validate(&self, entry: &PluginEntry) -> Result<()> {
        entry.validate()?;
        if self.schema != 1
            || self.module != entry.module
            || !self.class_id.eq_ignore_ascii_case(&entry.class_id)
        {
            return Err(OperationError::invalid(
                "Plugin parameter report identity mismatch",
            ));
        }
        if self.parameters.len() > 4096 {
            return Err(OperationError::invalid(
                "Plugin exposes too many parameters",
            ));
        }
        let text_valid = |value: &str| value.len() <= 4096 && !value.contains('\0');
        let mut ids = HashSet::new();
        for parameter in &self.parameters {
            if !ids.insert(parameter.id)
                || !parameter.value.is_finite()
                || !(0.0..=1.0).contains(&parameter.value)
                || !parameter.default.is_finite()
                || !(0.0..=1.0).contains(&parameter.default)
                || !text_valid(&parameter.name)
                || !text_valid(&parameter.unit)
                || parameter
                    .display
                    .as_ref()
                    .is_some_and(|value| !text_valid(value))
                || parameter.choices.iter().any(|value| !text_valid(value))
                || (!parameter.choices.is_empty()
                    && (parameter.step_count == 0
                        || parameter.step_count > 128
                        || parameter.choices.len() != parameter.step_count as usize + 1))
            {
                return Err(OperationError::invalid("Invalid plugin parameter metadata"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub module: PathBuf,
    pub class_id: String,
    #[serde(default)]
    pub bypassed: bool,
    #[serde(default)]
    pub parameters: BTreeMap<u32, f64>,
    pub state: Option<PluginState>,
}

impl PluginEntry {
    pub fn validate(&self) -> Result<()> {
        if self.name.len() > 1024 || self.name.contains('\0') {
            return Err(OperationError::invalid("Invalid plugin name"));
        }
        if self.id.is_empty() || self.id.len() > 128 || self.id.contains('\0') {
            return Err(OperationError::invalid("Invalid plugin instance ID"));
        }
        if !self.module.is_absolute() || self.module.as_os_str().to_string_lossy().contains('\0') {
            return Err(OperationError::invalid(
                "Plugin module path must be absolute and contain no NUL",
            ));
        }
        if self.class_id.len() != 32 || !self.class_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(OperationError::invalid(
                "Plugin class ID must contain 32 hexadecimal characters",
            ));
        }
        if self
            .parameters
            .values()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(OperationError::invalid(
                "Plugin parameters must be finite values in 0..=1",
            ));
        }
        if let Some(state) = &self.state
            && !state.uid.eq_ignore_ascii_case(&self.class_id)
        {
            return Err(OperationError::invalid(
                "Saved state belongs to another plugin class",
            ));
        }
        Ok(())
    }
}

/// An empty chain removes processing; bypassed entries remain persisted.
/// Instance IDs, not class IDs, distinguish repeated copies of one plugin.
pub fn validate_chain(entries: &[PluginEntry]) -> Result<()> {
    if entries.len() > 32 {
        return Err(OperationError::invalid("At most 32 plugins per input"));
    }
    let mut ids = HashSet::new();
    for entry in entries {
        entry.validate()?;
        if !ids.insert(&entry.id) {
            return Err(OperationError::invalid(
                "Plugin instance IDs must be unique",
            ));
        }
    }
    Ok(())
}
