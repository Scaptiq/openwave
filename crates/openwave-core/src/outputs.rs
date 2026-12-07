//! Backward-compatible single-output and fan-out selections.
use crate::model::{MatrixState, MixId, OperationError, Result};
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
    pub fn from_choices(choices: Vec<String>) -> Self {
        match choices.len() {
            0 => "none".into(),
            1 => Self::Single(choices.into_iter().next().expect("one choice")),
            _ => Self::Multiple(choices),
        }
    }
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

impl MatrixState {
    /// An explicit assignment transfers only those outputs, preserving all other feeds.
    pub fn assign_outputs(&mut self, mix: MixId, selection: OutputSelection) -> Result<()> {
        selection.validate()?;
        for choice in selection.choices() {
            crate::routing::validate_output_choice(choice)?;
        }
        let claimed: std::collections::HashSet<_> = selection
            .choices()
            .iter()
            .filter(|choice| !matches!(choice.as_str(), "auto" | "none"))
            .collect();
        for (other, current) in &mut self.outputs {
            if other == &mix {
                continue;
            }
            let remaining: Vec<_> = current
                .choices()
                .iter()
                .filter(|choice| !claimed.contains(choice))
                .cloned()
                .collect();
            if remaining.len() != current.choices().len() {
                *current = OutputSelection::from_choices(remaining);
            }
        }
        self.outputs.insert(mix, selection);
        Ok(())
    }

    /// Change the primary output for the mix currently selected for listening.
    /// Additional outputs remain assigned to that mix. Choosing automatic or
    /// unmonitored replaces the full selection because those modes cannot fan
    /// out to other devices.
    pub fn set_listening_output(&mut self, choice: String) -> Result<()> {
        let listening_mix = self.smart_switch()?.listening_mix;
        crate::routing::validate_output_choice(&choice)?;
        let mut choices = vec![choice.clone()];
        if !matches!(choice.as_str(), "auto" | "none")
            && let Some(current) = self.outputs.get(&listening_mix)
        {
            choices.extend(
                current
                    .choices()
                    .iter()
                    .skip(1)
                    .filter(|output| *output != &choice)
                    .cloned(),
            );
        }
        self.assign_manual_outputs(listening_mix, OutputSelection::from_choices(choices))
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
