//! Ordered VST3 instances shared by the offline and PipeWire workers.
use crate::{Result, effect::EffectRequest};
pub use openwave_core::plugins::PluginEntry as Entry;
use openwave_core::plugins::{CHAIN_REQUEST_LIMIT, PluginState, validate_chain};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use vst3_host::{AudioBuffers, Plugin, Vst3Host, plugin::PluginInfo};

#[cfg(target_os = "linux")]
mod editor;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChainRequest {
    pub sample_rate: u32,
    pub channels: usize,
    pub block_size: usize,
    pub effects: Vec<Entry>,
    /// Publish this live hardware-input chain as an additional capture source.
    #[serde(default)]
    pub publish_capture_source: bool,
    #[serde(skip)]
    pub legacy: bool,
}

impl ChainRequest {
    pub fn read(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(CHAIN_REQUEST_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > CHAIN_REQUEST_LIMIT {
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
                publish_capture_source: false,
                legacy: true,
                effects: vec![Entry {
                    id: "effect-0".into(),
                    name: String::new(),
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
        validate_chain(&self.effects)?;
        for entry in &self.effects {
            self.effect(entry).validate()?;
        }
        Ok(())
    }

    pub fn load(&self) -> Result<Chain> {
        self.validate()?;
        let mut chain = Chain {
            #[cfg(target_os = "linux")]
            editor: None,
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
                    info: plugin.info().clone(),
                    #[cfg(target_os = "linux")]
                    initial_latency: plugin.latency_samples(),
                    #[cfg(target_os = "linux")]
                    awaiting_audio: !entry.parameters.is_empty(),
                    #[cfg(target_os = "linux")]
                    used_editor: false,
                    plugin: Arc::new(Mutex::new(plugin)),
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
    plugin: Arc<Mutex<Plugin>>,
    _host: Vst3Host,
    info: PluginInfo,
    #[cfg(target_os = "linux")]
    initial_latency: u32,
    #[cfg(target_os = "linux")]
    awaiting_audio: bool,
    #[cfg(target_os = "linux")]
    used_editor: bool,
}

impl Instance {
    fn plugin(&self) -> MutexGuard<'_, Plugin> {
        self.plugin
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn snapshot_state(&self) -> Result<PluginState> {
        Ok(PluginState {
            uid: self.info.uid.clone(),
            plugin_name: self.info.name.clone(),
            state: self.plugin().save_state()?,
        })
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.plugin().stop_processing();
    }
}

pub struct Chain {
    // Drop the editor and its reference to the plugin before the chain entries.
    #[cfg(target_os = "linux")]
    editor: Option<editor::LiveEditor>,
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
                && let Err(error) = instance.plugin().start_processing()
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
        #[cfg(target_os = "linux")]
        drop(self.editor.take());
        let mut failure = None;
        for (_, instance) in &mut self.entries {
            if let Some(instance) = instance
                && let Err(error) = instance.plugin().stop_processing()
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
        Some(&self.entries.first()?.1.as_ref()?.info)
    }

    pub fn latency_samples(&self) -> Result<u32> {
        let mut total = 0u32;
        for (_, instance) in &self.entries {
            if let Some(instance) = instance {
                total = total
                    .checked_add(instance.plugin().latency_samples())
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
                sum.saturating_add(instance.plugin().tail_samples())
            })
    }

    /// State is attached to stable instance IDs, even for repeated plugin classes.
    /// Bypassed entries retain the original state without loading their module.
    pub fn snapshot(&self) -> Result<ChainRequest> {
        let mut effects = Vec::new();
        for (entry, instance) in &self.entries {
            let mut entry = entry.clone();
            if let Some(instance) = instance {
                entry.state = Some(instance.snapshot_state()?);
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
            publish_capture_source: false,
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
            // The live worker services editor events on this same owner thread.
            // Treat unexpected contention as an error instead of waiting in DSP.
            instance
                .plugin
                .try_lock()
                .map_err(|_| "plugin instance is unavailable for processing")?
                .process_audio(buffers)?;
            if buffers
                .outputs
                .iter()
                .any(|channel| channel[..frames].iter().any(|sample| !sample.is_finite()))
            {
                return Err("plugin produced non-finite chain audio".into());
            }
            #[cfg(target_os = "linux")]
            {
                instance.awaiting_audio = false;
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
