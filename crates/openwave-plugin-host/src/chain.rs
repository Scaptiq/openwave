//! Ordered VST3 instances shared by the offline and PipeWire workers.
use crate::{Result, effect::EffectRequest};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use vst3_host::{
    AudioBuffers, Plugin, Vst3Host,
    plugin::{PluginInfo, PluginPreset},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub module: PathBuf,
    pub class_id: String,
    #[serde(default)]
    pub bypassed: bool,
    #[serde(default)]
    pub parameters: BTreeMap<u32, f64>,
    pub state: Option<PluginPreset>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChainRequest {
    pub sample_rate: u32,
    pub channels: usize,
    pub block_size: usize,
    pub effects: Vec<Entry>,
    #[serde(skip)]
    pub legacy: bool,
}

impl ChainRequest {
    pub fn read(path: &Path) -> Result<Self> {
        const LIMIT: u64 = 32 * 1024 * 1024;
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err("plugin request too large".into());
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let request = if value.get("effects").is_some() {
            serde_json::from_value(value)?
        } else {
            let single: EffectRequest = serde_json::from_value(value)?;
            Self {
                sample_rate: single.sample_rate,
                channels: single.channels,
                block_size: single.block_size,
                legacy: true,
                effects: vec![Entry {
                    id: "effect-0".into(),
                    module: single.module,
                    class_id: single.class_id,
                    parameters: single.parameters,
                    state: single.state,
                    bypassed: false,
                }],
            }
        };
        request.validate()?;
        Ok(request)
    }

    fn effect(&self, entry: &Entry) -> EffectRequest {
        EffectRequest {
            module: entry.module.clone(),
            class_id: entry.class_id.clone(),
            sample_rate: self.sample_rate,
            channels: self.channels,
            block_size: self.block_size,
            parameters: entry.parameters.clone(),
            state: entry.state.clone(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.effects.is_empty() || self.effects.len() > 32 {
            return Err("a plugin chain must contain 1..=32 entries".into());
        }
        let mut ids = HashSet::new();
        for entry in &self.effects {
            if entry.id.is_empty()
                || entry.id.len() > 128
                || entry.id.contains('\0')
                || !ids.insert(&entry.id)
            {
                return Err("plugin instance IDs must be nonempty and unique".into());
            }
            self.effect(entry).validate()?;
        }
        Ok(())
    }

    pub fn load(&self) -> Result<Chain> {
        self.validate()?;
        let mut chain = Chain {
            entries: Vec::new(),
            sample_rate: self.sample_rate,
            channels: self.channels,
            capacity: self.block_size,
        };
        for entry in &self.effects {
            // Explicit bypass is allowed even if the native module is missing.
            // Retain its configuration/state without executing third-party code.
            let active = if entry.bypassed {
                None
            } else {
                let (host, plugin) = self.effect(entry).load()?;
                Some(Instance {
                    plugin,
                    _host: host,
                })
            };
            chain.entries.push((entry.clone(), active));
        }
        chain.latency_samples()?;
        Ok(chain)
    }
}

// Field order deliberately drops the plugin before the host it uses.
struct Instance {
    plugin: Plugin,
    _host: Vst3Host,
}
impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.plugin.stop_processing();
    }
}

pub struct Chain {
    entries: Vec<(Entry, Option<Instance>)>,
    sample_rate: u32,
    channels: usize,
    capacity: usize,
}

impl Chain {
    pub fn start(&mut self) -> Result<()> {
        let mut failure = None;
        for (_, instance) in &mut self.entries {
            if let Some(instance) = instance
                && let Err(error) = instance.plugin.start_processing()
            {
                failure = Some(error);
                break;
            }
        }
        if let Some(error) = failure {
            let _ = self.stop();
            return Err(error.into());
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        let mut failure = None;
        for (_, instance) in &mut self.entries {
            if let Some(instance) = instance
                && let Err(error) = instance.plugin.stop_processing()
            {
                failure.get_or_insert(error);
            }
        }
        match failure {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    pub fn first_info(&self) -> Option<&PluginInfo> {
        self.entries
            .first()?
            .1
            .as_ref()
            .map(|instance| instance.plugin.info())
    }

    pub fn latency_samples(&self) -> Result<u32> {
        let mut total = 0u32;
        for (_, instance) in &self.entries {
            if let Some(instance) = instance {
                total = total
                    .checked_add(instance.plugin.latency_samples())
                    .ok_or("plugin chain latency overflows")?;
            }
        }
        Ok(total)
    }

    pub fn tail_samples(&self) -> u32 {
        self.entries
            .iter()
            .filter_map(|(_, instance)| instance.as_ref())
            .fold(0u32, |sum, instance| {
                sum.saturating_add(instance.plugin.tail_samples())
            })
    }

    /// State is attached to stable instance IDs, even for repeated plugin classes.
    /// Bypassed entries retain the original state without loading their module.
    pub fn snapshot(&self) -> Result<ChainRequest> {
        let mut effects = Vec::new();
        for (entry, instance) in &self.entries {
            let mut entry = entry.clone();
            if let Some(instance) = instance {
                entry.state = Some(PluginPreset {
                    uid: instance.plugin.info().uid.clone(),
                    plugin_name: instance.plugin.info().name.clone(),
                    state: instance.plugin.save_state()?,
                });
                // Saved state is authoritative on recall, not old parameter overrides.
                entry.parameters.clear();
            }
            effects.push(entry);
        }
        Ok(ChainRequest {
            sample_rate: self.sample_rate,
            channels: self.channels,
            block_size: self.capacity,
            effects,
            legacy: false,
        })
    }

    /// Process in declared order using preallocated channel buffers. Consumers
    /// must discard output on error; an active failed plugin never becomes dry.
    pub fn process(&mut self, buffers: &mut AudioBuffers) -> Result<()> {
        let frames = buffers.block_size;
        if frames == 0
            || frames > self.capacity
            || buffers.sample_rate != self.sample_rate as f64
            || buffers.inputs.len() != self.channels
            || buffers.outputs.len() != self.channels
            || buffers
                .inputs
                .iter()
                .chain(&buffers.outputs)
                .any(|channel| channel.len() < frames)
        {
            return Err("plugin chain buffer format mismatch".into());
        }
        if buffers
            .inputs
            .iter()
            .any(|channel| channel[..frames].iter().any(|sample| !sample.is_finite()))
        {
            return Err("non-finite plugin chain input".into());
        }
        let mut processed = false;
        for (_, instance) in &mut self.entries {
            let Some(instance) = instance else {
                continue;
            };
            if processed {
                for (input, output) in buffers.inputs.iter_mut().zip(&buffers.outputs) {
                    input[..frames].copy_from_slice(&output[..frames]);
                }
            }
            for output in &mut buffers.outputs {
                output[..frames].fill(0.0);
            }
            instance.plugin.process_audio(buffers)?;
            if buffers
                .outputs
                .iter()
                .any(|channel| channel[..frames].iter().any(|sample| !sample.is_finite()))
            {
                return Err("plugin produced non-finite chain audio".into());
            }
            processed = true;
        }
        if !processed {
            for (input, output) in buffers.inputs.iter().zip(&mut buffers.outputs) {
                output[..frames].copy_from_slice(&input[..frames]);
            }
        }
        Ok(())
    }
}
