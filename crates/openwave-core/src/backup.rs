//! Versioned configuration archive. Validation never loads plugins or changes devices.
use crate::model::{
    MatrixState, OperationError, Preferences, Result, normalize_mixes, normalize_sources,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const CONFIG_FILES: [&str; 5] = [
    "sources.json",
    "mixdefs.json",
    "mixes.json",
    "ui-state.json",
    "scenes.json",
];
pub const MAX_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_CONFIGURATION_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SOUND_BACKUP_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_SOUND_MEDIA_BYTES: usize = 50_000_000;
pub const MAX_SOUND_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const SOUNDBOARD_FILE: &str = "soundboard.json";

/// Content-addressed media, encoded as lowercase hexadecimal for a portable,
/// self-contained JSON archive. Only blobs referenced by the library are kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoundboardBackup {
    pub library: Option<Value>,
    pub media: BTreeMap<String, String>,
    pub artwork: BTreeMap<String, String>,
}

pub fn encode_blob(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(DIGITS[usize::from(byte >> 4)] as char);
        encoded.push(DIGITS[usize::from(byte & 15)] as char);
    }
    encoded
}

pub fn decode_blob(encoded: &str, limit: usize) -> Result<Vec<u8>> {
    if encoded.is_empty() || encoded.len() % 2 != 0 || encoded.len() / 2 > limit {
        return Err(OperationError::invalid(
            "Invalid or oversized backup media blob",
        ));
    }
    fn digit(byte: u8) -> Result<u8> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(OperationError::invalid(
                "Backup media must use lowercase hexadecimal",
            )),
        }
    }
    encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| Ok(digit(pair[0])? * 16 + digit(pair[1])?))
        .collect()
}

impl SoundboardBackup {
    pub fn referenced(&self) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let Some(value) = &self.library else {
            return Ok((BTreeSet::new(), BTreeSet::new()));
        };
        // Validate the representation restore will actually publish, including
        // the library store's own bound after pretty-print expansion.
        let library =
            crate::soundboard::library::Library::decode(&serde_json::to_vec_pretty(value)?)?;
        Ok((
            library
                .sounds
                .iter()
                .map(|sound| sound.asset.clone())
                .collect(),
            library
                .sounds
                .iter()
                .filter_map(|sound| sound.image.clone())
                .collect(),
        ))
    }

    pub fn validate(&self) -> Result<()> {
        let (media, artwork) = self.referenced()?;
        if self.media.keys().cloned().collect::<BTreeSet<_>>() != media
            || self.artwork.keys().cloned().collect::<BTreeSet<_>>() != artwork
        {
            return Err(OperationError::invalid(
                "Soundboard backup must contain exactly its referenced media and artwork",
            ));
        }
        let mut total = 0usize;
        for (blobs, limit) in [
            (&self.media, MAX_SOUND_MEDIA_BYTES),
            (&self.artwork, MAX_SOUND_IMAGE_BYTES),
        ] {
            for (id, encoded) in blobs {
                total = total.checked_add(encoded.len() / 2).ok_or_else(|| {
                    OperationError::invalid("Soundboard backup exceeds media limit")
                })?;
                if total > MAX_SOUND_BACKUP_BYTES {
                    return Err(OperationError::invalid(
                        "Soundboard backup exceeds 96 MiB of media",
                    ));
                }
                let bytes = decode_blob(encoded, limit)?;
                if encode_blob(&Sha256::digest(&bytes)) != *id {
                    return Err(OperationError::invalid(
                        "Soundboard backup media does not match its content hash",
                    ));
                }
            }
        }
        Ok(())
    }
}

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
    /// Schema 1 archives omit this field and leave the existing Soundboard alone.
    /// Schema 2 always includes it; an absent library represents absent metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soundboard: Option<SoundboardBackup>,
}
impl ConfigurationBackup {
    /// Compare validated configurations without loading plugins or writing files.
    /// Metadata timestamps and producer versions do not create configuration changes.
    pub fn preview_against(&self, current: &Self) -> Result<RestorePreview> {
        self.validate()?;
        current.validate()?;
        let mut files: Vec<_> = CONFIG_FILES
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
        if let Some(target) = &self.soundboard {
            let before = current
                .soundboard
                .as_ref()
                .and_then(|backup| backup.library.as_ref());
            let after = target.library.as_ref();
            files.push(RestoreFileChange {
                name: SOUNDBOARD_FILE,
                action: if current.soundboard.as_ref() == Some(target) {
                    RestoreAction::Unchanged
                } else {
                    match (before, after) {
                        (None, None) => RestoreAction::Unchanged,
                        (None, Some(_)) => RestoreAction::Create,
                        (Some(_), None) => RestoreAction::Remove,
                        (Some(_), Some(_)) => RestoreAction::Replace,
                    }
                },
            });
        }
        Ok(RestorePreview {
            files,
            before: current.summary()?,
            after: self.summary()?,
        })
    }

    pub fn summary(&self) -> Result<ConfigurationSummary> {
        let lookup = |name| {
            self.files
                .get(name)
                .map(Option::as_ref)
                .ok_or_else(|| OperationError::invalid("Configuration backup is incomplete"))
        };
        let sources = lookup("sources.json")?
            .map(|value| normalize_sources(value.clone()))
            .transpose()?
            .unwrap_or_default();
        let mixes = lookup("mixdefs.json")?
            .map(|value| normalize_mixes(value.clone()))
            .transpose()?
            .unwrap_or_else(crate::model::default_mixes);
        let scenes = lookup("scenes.json")?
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
        if !matches!(
            (self.schema, self.soundboard.is_some()),
            (1, false) | (2, true)
        ) || self.application_version.trim().is_empty()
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
        if let Some(soundboard) = &self.soundboard {
            soundboard.validate()?;
        }
        for (name, value) in &self.files {
            let Some(value) = value else { continue };
            validate_configuration_file(name, value.clone())?;
        }
        Ok(())
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(OperationError::invalid(
                "Configuration backup exceeds 256 MiB",
            ));
        }
        let backup: Self = serde_json::from_slice(bytes)?;
        backup.validate()?;
        Ok(backup)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        struct Bounded(Vec<u8>);
        impl std::io::Write for Bounded {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > MAX_ARCHIVE_BYTES.saturating_sub(self.0.len()) {
                    return Err(std::io::Error::other(
                        "Configuration backup exceeds 256 MiB",
                    ));
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut output = Bounded(Vec::new());
        serde_json::to_writer_pretty(&mut output, self)?;
        Ok(output.0)
    }
}

/// Apply the same file validation to an archive or to a safely read local store.
pub fn validate_configuration_file(name: &str, value: Value) -> Result<()> {
    match name {
        "sources.json" => normalize_sources(value).map(drop),
        "mixdefs.json" => normalize_mixes(value).map(drop),
        "mixes.json" => MatrixState::from_value(value).map(drop),
        "ui-state.json" => Preferences::from_value(value).map(drop),
        "scenes.json" => crate::scenes::decode_store(value).map(drop),
        _ => Err(OperationError::invalid("Unknown configuration backup file")),
    }
}
