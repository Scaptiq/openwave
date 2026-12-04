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
