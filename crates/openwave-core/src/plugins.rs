//! Plugin configuration shared with worker IPC without importing a plugin ABI.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginState {
    pub uid: String,
    pub plugin_name: String,
    pub state: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginEntry {
    pub id: String,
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
