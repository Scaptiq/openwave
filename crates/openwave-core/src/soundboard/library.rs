//! Validated library metadata. Asset hashes identify managed content, never
//! arbitrary filesystem paths. Media bytes are owned by the runtime importer.
use super::Playback;
use crate::model::{OperationError, Result, SourceId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_LIBRARY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Category {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sound {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    /// Lowercase SHA-256 of the managed media asset.
    pub asset: String,
    pub image: Option<String>,
    /// Decoded length in 48 kHz stereo frames, checked again by the importer.
    pub frames: usize,
    pub playback: Playback,
    pub shortcut: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub schema: u32,
    pub output_source: Option<SourceId>,
    pub multiple: bool,
    pub background_shortcuts: bool,
    pub gain: f32,
    /// Vector order is the user's presentation order.
    pub categories: Vec<Category>,
    pub sounds: Vec<Sound>,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            schema: 1,
            output_source: None,
            multiple: false,
            background_shortcuts: false,
            gain: 1.0,
            categories: vec![],
            sounds: vec![],
        }
    }
}
fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}
fn asset(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
impl Library {
    pub fn validate(&self) -> Result<()> {
        if self.schema != 1
            || !self.gain.is_finite()
            || !(0.0..=1.0).contains(&self.gain)
            || self.categories.len() > 1024
            || self.sounds.len() > 10_000
        {
            return Err(OperationError::invalid(
                "Invalid soundboard library settings or size",
            ));
        }
        let mut categories = BTreeSet::new();
        for category in &self.categories {
            if !text(&category.id, 128)
                || !text(&category.name, 256)
                || !categories.insert(category.id.as_str())
            {
                return Err(OperationError::invalid(
                    "Invalid or duplicate soundboard category",
                ));
            }
        }
        let mut sounds = BTreeSet::new();
        let mut shortcuts = BTreeSet::new();
        for sound in &self.sounds {
            if !text(&sound.id, 128)
                || !text(&sound.name, 256)
                || !sounds.insert(sound.id.as_str())
                || !asset(&sound.asset)
                || sound.image.as_deref().is_some_and(|image| !asset(image))
                || sound
                    .category
                    .as_deref()
                    .is_some_and(|id| !categories.contains(id))
                || sound
                    .shortcut
                    .as_deref()
                    .is_some_and(|key| !text(key, 128) || !shortcuts.insert(key))
            {
                return Err(OperationError::invalid(
                    "Invalid soundboard entry, asset, category or shortcut",
                ));
            }
            sound.playback.validate_frames(sound.frames)?;
        }
        Ok(())
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_LIBRARY_BYTES {
            return Err(OperationError::invalid(
                "Soundboard library exceeds size limit",
            ));
        }
        let library: Self = serde_json::from_slice(bytes)?;
        library.validate()?;
        Ok(library)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() > MAX_LIBRARY_BYTES {
            return Err(OperationError::invalid(
                "Soundboard library exceeds size limit",
            ));
        }
        Ok(bytes)
    }
    /// Deleting a category keeps its sounds and media, moving them to Uncategorised.
    pub fn remove_category(&mut self, id: &str) {
        self.categories.retain(|category| category.id != id);
        for sound in &mut self.sounds {
            if sound.category.as_deref() == Some(id) {
                sound.category = None;
            }
        }
    }
    pub fn category_members(&self, id: Option<&str>) -> Vec<String> {
        self.sounds
            .iter()
            .filter(|sound| sound.category.as_deref() == id)
            .map(|sound| sound.id.clone())
            .collect()
    }
    /// Reorder within the observed category without changing metadata. All
    /// references are checked before mutation, including a stale destination.
    pub fn place_sound(
        &mut self,
        id: &str,
        category: Option<&str>,
        before: Option<&str>,
    ) -> Result<()> {
        let index = self
            .sounds
            .iter()
            .position(|sound| sound.id == id)
            .ok_or_else(|| OperationError::unavailable("Sound was removed"))?;
        if self.sounds[index].category.as_deref() != category {
            return Err(OperationError::invalid(
                "Sound changed category; refresh before moving",
            ));
        }
        if let Some(before) = before {
            let destination = self
                .sounds
                .iter()
                .find(|sound| sound.id == before)
                .ok_or_else(|| OperationError::unavailable("Destination sound was removed"))?;
            if destination.category.as_deref() != category {
                return Err(OperationError::invalid(
                    "Destination sound changed category",
                ));
            }
        }
        if before == Some(id) {
            return Ok(());
        }
        let sound = self.sounds.remove(index);
        let destination = match before {
            Some(id) => self
                .sounds
                .iter()
                .position(|sound| sound.id == id)
                .expect("checked destination"),
            None => self
                .sounds
                .iter()
                .rposition(|sound| sound.category.as_deref() == category)
                .map_or(index.min(self.sounds.len()), |index| index + 1),
        };
        self.sounds.insert(destination, sound);
        Ok(())
    }
}
