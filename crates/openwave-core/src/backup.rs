//! Versioned configuration archive. Validation never loads plugins or changes devices.
use crate::model::{
    MatrixState, OperationError, Preferences, Result, normalize_mixes, normalize_sources,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const CONFIG_FILES: [&str; 5] = [
    "sources.json",
    "mixdefs.json",
    "mixes.json",
    "ui-state.json",
    "scenes.json",
];
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreAction {
    Unchanged,
    Create,
    Replace,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreFileChange {
    pub name: &'static str,
    pub action: RestoreAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationSummary {
    pub sources: usize,
    pub mixes: usize,
    pub scenes: usize,
    pub plugins: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePreview {
    pub files: Vec<RestoreFileChange>,
    pub before: ConfigurationSummary,
    pub after: ConfigurationSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationBackup {
    pub schema: u32,
    pub application_version: String,
    pub created_unix_seconds: u64,
    /// Every owned store is represented; null means that file did not exist.
    /// Original JSON is retained, including extension fields and plugin state.
    pub files: BTreeMap<String, Option<Value>>,
}
impl ConfigurationBackup {
    /// Compare validated configurations without loading plugins or writing files.
    /// Metadata timestamps and producer versions do not create configuration changes.
    pub fn preview_against(&self, current: &Self) -> Result<RestorePreview> {
        self.validate()?;
        current.validate()?;
        let files = CONFIG_FILES
            .iter()
            .map(|name| {
                let before = &current.files[*name];
                let after = &self.files[*name];
                let action = if before == after {
                    RestoreAction::Unchanged
                } else {
                    match (before, after) {
                        (None, Some(_)) => RestoreAction::Create,
                        (Some(_), None) => RestoreAction::Remove,
                        (Some(_), Some(_)) => RestoreAction::Replace,
                        (None, None) => RestoreAction::Unchanged,
                    }
                };
                RestoreFileChange { name, action }
            })
            .collect();
        Ok(RestorePreview {
            files,
            before: current.summary()?,
            after: self.summary()?,
        })
    }

    fn summary(&self) -> Result<ConfigurationSummary> {
        let sources = self.files["sources.json"]
            .as_ref()
            .map(|value| normalize_sources(value.clone()))
            .transpose()?
            .unwrap_or_default();
        let mixes = self.files["mixdefs.json"]
            .as_ref()
            .map(|value| normalize_mixes(value.clone()))
            .transpose()?
            .unwrap_or_else(crate::model::default_mixes);
        let scenes = self.files["scenes.json"]
            .as_ref()
            .map(|value| crate::scenes::decode_store(value.clone()))
            .transpose()?
            .unwrap_or_default();
        Ok(ConfigurationSummary {
            plugins: sources.values().map(|source| source.plugins.len()).sum(),
            sources: sources.len(),
            mixes: mixes.len(),
            scenes: scenes.len(),
        })
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema != 1
            || self.application_version.trim().is_empty()
            || self.application_version.len() > 128
            || self.files.len() != CONFIG_FILES.len()
            || CONFIG_FILES
                .iter()
                .any(|name| !self.files.contains_key(*name))
        {
            return Err(OperationError::invalid(
                "Unsupported or incomplete configuration backup",
            ));
        }
        for (name, value) in &self.files {
            let Some(value) = value else { continue };
            match name.as_str() {
                "sources.json" => {
                    normalize_sources(value.clone())?;
                }
                "mixdefs.json" => {
                    normalize_mixes(value.clone())?;
                }
                "mixes.json" => {
                    MatrixState::from_value(value.clone())?;
                }
                "ui-state.json" => {
                    Preferences::from_value(value.clone())?;
                }
                "scenes.json" => {
                    crate::scenes::decode_store(value.clone())?;
                }
                _ => return Err(OperationError::invalid("Unknown configuration backup file")),
            }
        }
        Ok(())
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(OperationError::invalid(
                "Configuration backup exceeds 64 MiB",
            ));
        }
        let backup: Self = serde_json::from_slice(bytes)?;
        backup.validate()?;
        Ok(backup)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(OperationError::invalid(
                "Configuration backup exceeds 64 MiB",
            ));
        }
        Ok(bytes)
    }
}
