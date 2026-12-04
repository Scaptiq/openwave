//! Backward-compatible single-output and fan-out selections.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum OutputSelection {
    Single(String),
    Multiple(Vec<String>),
}

impl From<String> for OutputSelection {
    fn from(value: String) -> Self {
        Self::Single(value)
    }
}
impl From<&str> for OutputSelection {
    fn from(value: &str) -> Self {
        Self::Single(value.into())
    }
}
impl OutputSelection {
    pub fn choices(&self) -> &[String] {
        match self {
            Self::Single(value) => std::slice::from_ref(value),
            Self::Multiple(values) => values,
        }
    }
    pub fn primary(&self) -> &str {
        self.choices().first().map(String::as_str).unwrap_or("none")
    }
    pub fn validate(&self) -> Result<()> {
        let choices = self.choices();
        if choices.is_empty() {
            return Err(OperationError::invalid(
                "Output list must not be empty; use none for no monitoring",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for choice in choices {
            if choice.is_empty() || choice.contains('\0') || !seen.insert(choice) {
                return Err(OperationError::invalid(
                    "Output choices must be nonempty and unique",
                ));
            }
            if choices.len() > 1 && matches!(choice.as_str(), "auto" | "none") {
                return Err(OperationError::invalid(
                    "Automatic and unmonitored outputs cannot be combined with other outputs",
                ));
            }
        }
        Ok(())
    }
}
impl<'de> Deserialize<'de> for OutputSelection {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Single(String),
            Multiple(Vec<String>),
        }
        let value = match Wire::deserialize(deserializer)? {
            Wire::Single(value) => Self::Single(value),
            Wire::Multiple(values) => Self::Multiple(values),
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}
