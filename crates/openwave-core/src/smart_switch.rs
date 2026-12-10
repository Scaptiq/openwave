//! Ordered main-output selection; disconnected preferences are retained.
use crate::{
    model::{MatrixState, MixId, OperationError, OutputSnapshot, Result},
    outputs::OutputSelection,
};
use serde::{Deserialize, Serialize};

/// UI actions are applied to the controller's current policy, never to a stale
/// snapshot copied by an earlier click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartSwitchEdit {
    SetEnabled {
        mix: MixId,
        enabled: bool,
    },
    Add(String),
    Remove(String),
    Move {
        device: String,
        offset: i8,
    },
    Place {
        device: String,
        target: String,
        after: bool,
    },
}

impl SmartSwitchEdit {
    pub fn apply(&self, policy: &mut SmartSwitch) -> Result<()> {
        let mut next = policy.clone();
        match self {
            Self::SetEnabled { mix, enabled } => {
                if *enabled || next.listening_mix == *mix {
                    next.enabled = *enabled;
                    next.listening_mix = mix.clone();
                }
            }
            Self::Add(device) => {
                if !next.priority.contains(device) {
                    next.priority.push(device.clone());
                }
            }
            Self::Remove(device) => {
                next.priority.retain(|name| name != device);
                if next.priority.is_empty() {
                    next.enabled = false;
                }
            }
            Self::Move { device, offset } => {
                if !matches!(offset, -1 | 1) {
                    return Err(OperationError::invalid(
                        "Priority moves must be one position",
                    ));
                }
                if let Some(position) = next.priority.iter().position(|name| name == device) {
                    let destination = position as isize + *offset as isize;
                    if destination >= 0 && (destination as usize) < next.priority.len() {
                        next.priority.swap(position, destination as usize);
                    }
                }
            }
            Self::Place {
                device,
                target,
                after,
            } => {
                // A stale drag must never resurrect a removed preference.
                if device != target && next.priority.contains(target) {
                    if let Some(position) = next.priority.iter().position(|name| name == device) {
                        let name = next.priority.remove(position);
                        let target_position = next
                            .priority
                            .iter()
                            .position(|name| name == target)
                            .expect("distinct target remains");
                        next.priority
                            .insert(target_position + usize::from(*after), name);
                    }
                }
            }
        }
        next.validate()?;
        *policy = next;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Wire")]
pub struct SmartSwitch {
    pub enabled: bool,
    pub listening_mix: MixId,
    pub priority: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    enabled: bool,
    listening_mix: MixId,
    priority: Vec<String>,
}
impl TryFrom<Wire> for SmartSwitch {
    type Error = OperationError;
    fn try_from(wire: Wire) -> Result<Self> {
        let value = Self {
            enabled: wire.enabled,
            listening_mix: wire.listening_mix,
            priority: wire.priority,
        };
        value.validate()?;
        Ok(value)
    }
}
impl SmartSwitch {
    /// Missing graph observations preserve the last route. A successful empty
    /// snapshot, in contrast, means every preferred device is disconnected.
    pub fn reconcile_observation(
        &self,
        matrix: &mut MatrixState,
        available: Option<&[OutputSnapshot]>,
    ) -> Result<bool> {
        self.validate()?;
        match available {
            Some(outputs) => self.reconcile(matrix, outputs),
            None => Ok(false),
        }
    }
    pub fn disabled(listening_mix: MixId) -> Self {
        Self {
            enabled: false,
            listening_mix,
            priority: Vec::new(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.enabled && self.priority.is_empty() {
            return Err(OperationError::invalid(
                "Choose at least one preferred output before enabling Smart Switch",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for name in &self.priority {
            crate::routing::validate_output_choice(name)?;
            if matches!(name.as_str(), "auto" | "none") || !seen.insert(name) {
                return Err(OperationError::invalid(
                    "Smart Switch requires unique explicit output devices",
                ));
            }
        }
        Ok(())
    }
    /// Call only with a successful, current output observation. Unknown graph
    /// state must not be interpreted as every device being disconnected.
    pub fn selected<'a>(&'a self, available: &[OutputSnapshot]) -> Result<Option<&'a str>> {
        self.validate()?;
        if !self.enabled {
            return Ok(None);
        }
        Ok(self
            .priority
            .iter()
            .find(|name| {
                available
                    .iter()
                    .filter(|output| output.node_name == **name)
                    .count()
                    == 1
            })
            .map(String::as_str))
    }
    /// Only the active device is transferred from another mix; unused fallback
    /// devices remain available to other mixes until they are actually selected.
    pub fn reconcile(
        &self,
        matrix: &mut MatrixState,
        available: &[OutputSnapshot],
    ) -> Result<bool> {
        let selected = self.selected(available)?;
        if !self.enabled {
            return Ok(false);
        }
        // Only the main (first) device changes; other outputs of the listening mix stay.
        // Without a connected preference the mix falls back to automatic choice.
        let rest: Vec<String> = matrix
            .outputs
            .get(&self.listening_mix)
            .map(|current| {
                current
                    .choices()
                    .iter()
                    .skip(1)
                    .filter(|choice| {
                        !matches!(choice.as_str(), "auto" | "none")
                            && !self.priority.contains(choice)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let selection = match selected {
            Some(device) => OutputSelection::from_choices(
                std::iter::once(device.to_owned()).chain(rest).collect(),
            ),
            None if rest.is_empty() => "auto".into(),
            None => OutputSelection::from_choices(rest),
        };
        let mut next = matrix.clone();
        next.assign_outputs(self.listening_mix.clone(), selection)?;
        let changed = next != *matrix;
        *matrix = next;
        Ok(changed)
    }
    /// A valid manual selection of the listening mix exits automatic mode.
    pub fn select_manual(
        &mut self,
        matrix: &mut MatrixState,
        selection: OutputSelection,
    ) -> Result<()> {
        matrix.assign_outputs(self.listening_mix.clone(), selection)?;
        self.enabled = false;
        Ok(())
    }
}

impl MatrixState {
    /// Manual output edits and scene output recall stop automatic switching
    /// only when they address the mix being listened to.
    pub fn assign_manual_outputs(&mut self, mix: MixId, selection: OutputSelection) -> Result<()> {
        let mut policy = self.smart_switch()?;
        let mut next = self.clone();
        let main = self
            .outputs
            .get(&policy.listening_mix)
            .map(|current| current.primary().to_owned());
        next.assign_outputs(mix.clone(), selection.clone())?;
        if policy.enabled
            && policy.listening_mix != mix
            && main.as_deref().is_some_and(|main| {
                !matches!(main, "auto" | "none") && selection.choices().iter().any(|c| c == main)
            })
        {
            // The listening mix is the mix that holds the main device.
            policy.listening_mix = mix;
            next.set_smart_switch(&policy)?;
        } else if policy.enabled && policy.listening_mix == mix {
            policy.enabled = false;
            next.set_smart_switch(&policy)?;
        }
        *self = next;
        Ok(())
    }
    /// Legacy configurations have automatic switching disabled.
    pub fn smart_switch(&self) -> Result<SmartSwitch> {
        match self.extra.get("smart_switch") {
            Some(value) => Ok(serde_json::from_value(value.clone())?),
            None => Ok(SmartSwitch::disabled(MixId::new("personal")?)),
        }
    }

    pub fn set_smart_switch(&mut self, policy: &SmartSwitch) -> Result<()> {
        policy.validate()?;
        let value = serde_json::to_value(policy)?;
        self.extra.insert("smart_switch".into(), value);
        Ok(())
    }
}
