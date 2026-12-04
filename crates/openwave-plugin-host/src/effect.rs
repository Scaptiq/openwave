use crate::Result;
use openwave_core::plugins::PluginState;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use vst3_host::{Plugin, Vst3Host};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectRequest {
    pub module: PathBuf,
    pub class_id: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub block_size: usize,
    #[serde(default)]
    pub parameters: BTreeMap<u32, f64>,
    pub state: Option<PluginState>,
}

impl EffectRequest {
    pub fn read(path: &Path) -> Result<Self> {
        const LIMIT: u64 = 32 * 1024 * 1024;
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err("plugin request too large".into());
        }
        let request: Self = serde_json::from_slice(&bytes)?;
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<()> {
        if !self.module.is_absolute() {
            return Err("plugin module path must be absolute".into());
        }
        if self.class_id.len() != 32 || !self.class_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("class_id must contain 32 hexadecimal characters".into());
        }
        if !(8000..=192000).contains(&self.sample_rate)
            || !(1..=2).contains(&self.channels)
            || !(16..=4096).contains(&self.block_size)
        {
            return Err("unsupported audio format or block size".into());
        }
        if self
            .parameters
            .values()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err("plugin parameters must be finite normalized values in 0..=1".into());
        }
        if let Some(state) = &self.state
            && !state.uid.eq_ignore_ascii_case(&self.class_id)
        {
            return Err("saved state belongs to another plugin class".into());
        }
        Ok(())
    }

    /// Keep the returned host alive until after the plugin is dropped.
    pub fn load(&self) -> Result<(Vst3Host, Plugin)> {
        self.validate()?;
        let mut host = Vst3Host::builder()
            .sample_rate(self.sample_rate as f64)
            .block_size(self.block_size)
            .input_channels(self.channels)
            .output_channels(self.channels)
            .build()?;
        let mut plugin = host.load_plugin_class(&self.module, &self.class_id)?;
        if let Some(state) = &self.state {
            plugin.load_state(&state.state)?;
        }
        let layout = plugin.audio_bus_layout()?;
        if layout.inputs.len() != 1
            || layout.outputs.len() != 1
            || layout.inputs[0].channel_count != self.channels
            || layout.outputs[0].channel_count != self.channels
            || !layout.inputs[0].active
            || !layout.outputs[0].active
        {
            return Err(
                "worker requires one active input/output bus matching the requested channels"
                    .into(),
            );
        }
        let parameters = plugin.get_parameters()?;
        for (id, value) in &self.parameters {
            let parameter = parameters
                .iter()
                .find(|parameter| parameter.id == *id)
                .ok_or_else(|| format!("unknown plugin parameter {id}"))?;
            if parameter.is_read_only {
                return Err(format!("plugin parameter {id} is read-only").into());
            }
            plugin.set_parameter(*id, *value)?;
        }
        Ok((host, plugin))
    }
}
