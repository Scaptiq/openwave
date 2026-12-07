//! Interactive signal-flow analysis and routing/mute/double-monitoring explanations.
use std::collections::{HashMap, HashSet};

use crate::{
    effects::FxSettings,
    model::{
        AppSnapshot, LevelState, MixId, OutputSnapshot, Source, SourceId, SourceKind, UnitId,
        UnitSnapshot,
    },
    protocol::{ConnectedIdentity, device_for_capture},
    routing::{
        OutputDecision, SilentOutput, claim_streams, mix_capture_name, resolve_mix_outputs,
        resolve_output_with_wave,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowStatus {
    Active,
    Muted,
    Idle,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowSelection {
    Source(SourceId),
    Mix(MixId),
    Output(MixId, String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceFlow {
    pub id: SourceId,
    pub name: String,
    pub kind: SourceKind,
    pub group: String,
    pub level: f64,
    pub muted: bool,
    pub hardware_muted: Option<bool>,
    pub bound_unit: Option<UnitId>,
    pub live_inputs: usize,
    pub processing: Vec<String>,
    pub status: FlowStatus,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixFlow {
    pub id: MixId,
    pub name: String,
    pub capture_node: String,
    pub level: f64,
    pub muted: bool,
    pub listening: bool,
    pub smart_switch_active: bool,
    pub active_sends: usize,
    pub status: FlowStatus,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SendFlow {
    pub source: SourceId,
    pub mix: MixId,
    pub level: f64,
    pub muted: bool,
    pub passing_audio: bool,
    pub double_monitoring: bool,
    pub status: FlowStatus,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputFlow {
    pub mix: MixId,
    pub choice: String,
    pub resolved_node: Option<String>,
    pub label: String,
    pub double_monitoring: bool,
    pub status: FlowStatus,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioFlowGraph {
    pub sources: Vec<SourceFlow>,
    pub mixes: Vec<MixFlow>,
    pub sends: Vec<SendFlow>,
    pub outputs: Vec<OutputFlow>,
    pub double_monitoring_warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTrace {
    pub summary: String,
    pub highlighted_sources: HashSet<SourceId>,
    pub highlighted_mixes: HashSet<MixId>,
    pub highlighted_sends: HashSet<(SourceId, MixId)>,
    pub highlighted_outputs: HashSet<(MixId, String)>,
    pub steps: Vec<String>,
}

impl AudioFlowGraph {
    /// Inspect an `AppSnapshot` and compute end-to-end signal paths, mute/routing
    /// explanations, and hardware/software double-monitoring warnings.
    pub fn analyze(snapshot: &AppSnapshot) -> Self {
        let claims = claim_streams(&snapshot.desired.sources, &snapshot.streams);
        let smart_switch = snapshot.desired.matrix.smart_switch().ok();
        let output_assignments = resolve_mix_outputs(
            &snapshot.desired.mixes,
            &snapshot.desired.matrix,
            &snapshot.outputs,
            snapshot.default_output.as_deref(),
            None,
        )
        .unwrap_or_default();

        let connected_units: Vec<ConnectedIdentity<'_>> = snapshot
            .units
            .iter()
            .map(|unit| ConnectedIdentity {
                unit: unit.id,
                serial: &unit.info.serial,
                connected: true,
            })
            .collect();
        let unit_by_id: HashMap<UnitId, &UnitSnapshot> =
            snapshot.units.iter().map(|unit| (unit.id, unit)).collect();

        let mut sources = Vec::with_capacity(snapshot.desired.sources.len());
        let mut source_live = HashMap::new();
        let mut source_passing = HashMap::new();
        let mut source_units = HashMap::new();

        for (id, source) in &snapshot.desired.sources {
            let live_inputs = match source.kind {
                SourceKind::Device => usize::from(
                    snapshot
                        .captures
                        .iter()
                        .any(|capture| capture.node_name == source.node_name),
                ),
                SourceKind::App => claims.get(id).map_or(0, Vec::len),
            };
            let bound_unit = bound_unit_for_source(source, snapshot, &connected_units);
            let unit_ref = bound_unit.and_then(|unit_id| unit_by_id.get(&unit_id).copied());
            let hardware_muted = unit_ref.and_then(UnitSnapshot::effective_mute);
            let processing = describe_processing(
                source,
                snapshot.pending_fx.get(id).or(source.fx.as_ref()),
                unit_ref,
            );
            let plugin_error = snapshot
                .errors
                .iter()
                .find(|issue| issue.target == format!("plugins:{id}"))
                .map(|issue| issue.message.clone());

            let mut issues = Vec::new();
            if live_inputs == 0 {
                issues.push(match source.kind {
                    SourceKind::Device => format!(
                        "Capture device '{}' ({}) is disconnected.",
                        source.name, source.node_name
                    ),
                    SourceKind::App => format!(
                        "No active audio stream currently matches '{}'.",
                        source.name
                    ),
                });
            }
            if source.muted {
                if !source.group.is_empty() {
                    issues.push(format!(
                        "Source is muted (exclusivity group '{}').",
                        source.group
                    ));
                } else {
                    issues.push("Source is muted in OpenWave.".into());
                }
            }
            if hardware_muted == Some(true) {
                issues.push("Hardware unit is muted on the device.".into());
            }
            if source.level <= 0.0 {
                issues.push("Source trim fader is at 0%.".into());
            }
            if let Some(error) = plugin_error {
                issues.push(format!("Plugin worker error: {error}"));
            }

            let passing = live_inputs > 0
                && !source.muted
                && hardware_muted != Some(true)
                && source.level > 0.0;
            let status = if issues
                .iter()
                .any(|issue| issue.starts_with("Plugin worker"))
            {
                FlowStatus::Error
            } else if source.muted || hardware_muted == Some(true) {
                FlowStatus::Muted
            } else if live_inputs == 0 || source.level <= 0.0 {
                FlowStatus::Idle
            } else {
                FlowStatus::Active
            };

            source_live.insert(id.clone(), live_inputs > 0);
            source_passing.insert(id.clone(), passing);
            if let Some(unit_id) = bound_unit {
                source_units.insert(id.clone(), unit_id);
            }
            sources.push(SourceFlow {
                id: id.clone(),
                name: source.name.clone(),
                kind: source.kind,
                group: source.group.clone(),
                level: source.level,
                muted: source.muted,
                hardware_muted,
                bound_unit,
                live_inputs,
                processing,
                status,
                issues,
            });
        }

        // First resolve outputs per mix so send analysis can detect double monitoring.
        let mut mix_resolved_outputs: HashMap<MixId, Vec<(String, Option<&OutputSnapshot>)>> =
            HashMap::new();
        for mix_id in snapshot.desired.mixes.keys() {
            let choices: Vec<String> = snapshot
                .desired
                .matrix
                .outputs
                .get(mix_id)
                .map(|selection| selection.choices().to_vec())
                .unwrap_or_else(|| vec![snapshot.desired.matrix.output(mix_id).to_owned()]);
            let entries = choices
                .into_iter()
                .enumerate()
                .map(|(index, choice)| {
                    let assigned = output_assignments.get(&(mix_id.clone(), index)).copied();
                    (choice, assigned)
                })
                .collect();
            mix_resolved_outputs.insert(mix_id.clone(), entries);
        }

        let mut sends = Vec::new();
        let mut double_monitoring_warnings = Vec::new();
        let mut mix_active_sends: HashMap<MixId, usize> = HashMap::new();
        let mut output_double_monitored: HashSet<(MixId, String)> = HashSet::new();

        for (source_id, source) in &snapshot.desired.sources {
            let src_passing = source_passing.get(source_id).copied().unwrap_or(false);
            let src_unit = source_units
                .get(source_id)
                .copied()
                .and_then(|unit_id| unit_by_id.get(&unit_id).copied());

            for (mix_id, mix) in &snapshot.desired.mixes {
                let key = format!("{source_id}.{mix_id}");
                let cell = snapshot
                    .pending_cells
                    .get(&key)
                    .or_else(|| snapshot.desired.matrix.cells.get(&key))
                    .cloned()
                    .unwrap_or(LevelState {
                        volume: 0.0,
                        muted: true,
                        ..LevelState::default()
                    });
                let master = snapshot
                    .desired
                    .matrix
                    .volumes
                    .get(mix_id)
                    .cloned()
                    .unwrap_or(LevelState {
                        volume: 1.0,
                        muted: false,
                        ..LevelState::default()
                    });
                let cell_passing = src_passing && !cell.muted && cell.volume > 0.0;
                if cell_passing {
                    *mix_active_sends.entry(mix_id.clone()).or_insert(0) += 1;
                }

                let mut double_monitoring = false;
                if cell_passing
                    && !master.muted
                    && master.volume > 0.0
                    && let Some(unit) = src_unit
                    && unit_direct_monitoring_active(unit)
                    && let Some(entries) = mix_resolved_outputs.get(mix_id)
                {
                    for (choice, assigned) in entries {
                        if let Some(output) = assigned
                            && output_matches_unit(output, unit, &connected_units)
                        {
                            double_monitoring = true;
                            output_double_monitored.insert((mix_id.clone(), choice.clone()));
                            let warning = format!(
                                "Double monitoring on '{}': hardware direct monitor is active while '{}' routes into '{}' ({}). Turn Monitor Mix toward PC or mute this send.",
                                unit.id.profile.profile().display_name,
                                source.name,
                                mix.name,
                                output.name
                            );
                            if !double_monitoring_warnings.contains(&warning) {
                                double_monitoring_warnings.push(warning);
                            }
                        }
                    }
                }

                let mut reasons = Vec::new();
                if !source_live.get(source_id).copied().unwrap_or(false) {
                    reasons.push("Waiting for live input signal".into());
                }
                if source.muted {
                    reasons.push("Source is muted".into());
                }
                if source_units
                    .get(source_id)
                    .and_then(|unit_id| unit_by_id.get(unit_id))
                    .and_then(|unit| unit.effective_mute())
                    == Some(true)
                {
                    reasons.push("Hardware device is muted".into());
                }
                if source.level <= 0.0 {
                    reasons.push("Source trim is 0%".into());
                }
                if cell.muted {
                    reasons.push(format!("Send to '{}' is muted", mix.name));
                } else if cell.volume <= 0.0 {
                    reasons.push(format!("Send level to '{}' is 0%", mix.name));
                }
                if double_monitoring {
                    reasons.push(
                        "Double monitoring: hardware direct monitor and software monitoring are both active"
                            .into(),
                    );
                }

                let status = if double_monitoring {
                    FlowStatus::Warning
                } else if cell.muted || source.muted {
                    FlowStatus::Muted
                } else if !cell_passing {
                    FlowStatus::Idle
                } else {
                    FlowStatus::Active
                };
                let explanation = if reasons.is_empty() {
                    format!("Active at {:.0}% into '{}'", cell.volume * 100.0, mix.name)
                } else {
                    reasons.join("; ")
                };

                sends.push(SendFlow {
                    source: source_id.clone(),
                    mix: mix_id.clone(),
                    level: cell.volume,
                    muted: cell.muted,
                    passing_audio: cell_passing,
                    double_monitoring,
                    status,
                    explanation,
                });
            }
        }

        let mut mixes = Vec::with_capacity(snapshot.desired.mixes.len());
        let mut outputs = Vec::new();
        for (mix_id, mix) in &snapshot.desired.mixes {
            let master = snapshot
                .desired
                .matrix
                .volumes
                .get(mix_id)
                .cloned()
                .unwrap_or(LevelState {
                    volume: 1.0,
                    muted: false,
                    ..LevelState::default()
                });
            let active_sends = mix_active_sends.get(mix_id).copied().unwrap_or(0);
            let listening = smart_switch
                .as_ref()
                .is_some_and(|policy| &policy.listening_mix == mix_id);
            let smart_switch_active = smart_switch
                .as_ref()
                .is_some_and(|policy| policy.enabled && &policy.listening_mix == mix_id);

            let mut mix_issues = Vec::new();
            if master.muted {
                mix_issues.push("Mix master is muted.".into());
            }
            if master.volume <= 0.0 {
                mix_issues.push("Mix master volume is 0%.".into());
            }
            if active_sends == 0 {
                mix_issues.push("No active unmuted sources feed this mix.".into());
            }

            let mix_status = if master.muted {
                FlowStatus::Muted
            } else if master.volume <= 0.0 || active_sends == 0 {
                FlowStatus::Idle
            } else {
                FlowStatus::Active
            };
            mixes.push(MixFlow {
                id: mix_id.clone(),
                name: mix.name.clone(),
                capture_node: mix_capture_name(mix_id),
                level: master.volume,
                muted: master.muted,
                listening,
                smart_switch_active,
                active_sends,
                status: mix_status,
                issues: mix_issues,
            });

            let entries = mix_resolved_outputs
                .get(mix_id)
                .cloned()
                .unwrap_or_default();
            for (choice, assigned) in entries {
                let is_double = output_double_monitored.contains(&(mix_id.clone(), choice.clone()));
                let (resolved_node, label, mut status, mut explanation) = if let Some(output) =
                    assigned
                {
                    (
                        Some(output.node_name.clone()),
                        output.name.clone(),
                        if master.muted || active_sends == 0 {
                            FlowStatus::Idle
                        } else {
                            FlowStatus::Active
                        },
                        if choice == "auto" {
                            format!("Automatic selected '{}'", output.name)
                        } else if smart_switch_active {
                            format!("Smart Switch routed to '{}'", output.name)
                        } else {
                            format!("Monitoring on '{}'", output.name)
                        },
                    )
                } else {
                    match resolve_output_with_wave(
                        &choice,
                        &snapshot.outputs,
                        snapshot.default_output.as_deref(),
                        None,
                    ) {
                        Ok(OutputDecision::Monitor(output)) => (
                            None,
                            format!("{} (claimed by another mix)", output.name),
                            FlowStatus::Warning,
                            format!(
                                "'{}' is already claimed by another mix, so '{}' does not output to it.",
                                output.name, mix.name
                            ),
                        ),
                        Ok(OutputDecision::Silent(SilentOutput::NotMonitored)) => (
                            None,
                            "Not monitored".into(),
                            FlowStatus::Idle,
                            "Mix monitoring is set to Not monitored (capture node still publishes)."
                                .into(),
                        ),
                        Ok(OutputDecision::Silent(SilentOutput::MissingExplicit)) => (
                            None,
                            format!("{choice} (disconnected)"),
                            FlowStatus::Warning,
                            format!(
                                "Selected output '{choice}' is disconnected; mix stays silent without falling back."
                            ),
                        ),
                        Ok(OutputDecision::Silent(SilentOutput::NoEligibleOutput)) => (
                            None,
                            "No eligible output".into(),
                            FlowStatus::Warning,
                            "No eligible non-OpenWave output device is connected.".into(),
                        ),
                        Ok(OutputDecision::Silent(SilentOutput::AmbiguousIdentity)) => (
                            None,
                            format!("{choice} (ambiguous)"),
                            FlowStatus::Error,
                            format!(
                                "Multiple outputs share name '{choice}'; routing stays silent to avoid ambiguity."
                            ),
                        ),
                        Err(error) => (
                            None,
                            format!("{choice} (invalid)"),
                            FlowStatus::Error,
                            format!("Invalid output choice '{choice}': {error}"),
                        ),
                    }
                };
                if is_double {
                    status = FlowStatus::Warning;
                    explanation
                        .push_str(" Double monitoring is active with hardware direct monitor.");
                } else if status == FlowStatus::Active && master.muted {
                    status = FlowStatus::Muted;
                    explanation = format!(
                        "Output '{}' is silent because '{}' master is muted.",
                        label, mix.name
                    );
                }
                outputs.push(OutputFlow {
                    mix: mix_id.clone(),
                    choice,
                    resolved_node,
                    label,
                    double_monitoring: is_double,
                    status,
                    explanation,
                });
            }
        }

        Self {
            sources,
            mixes,
            sends,
            outputs,
            double_monitoring_warnings,
        }
    }

    /// Trace every connected node and step-by-step explanation for a clicked Source, Mix, or Output.
    pub fn trace(&self, selection: &FlowSelection) -> FlowTrace {
        let mut highlighted_sources = HashSet::new();
        let mut highlighted_mixes = HashSet::new();
        let mut highlighted_sends = HashSet::new();
        let mut highlighted_outputs = HashSet::new();
        let mut steps = Vec::new();

        let summary = match selection {
            FlowSelection::Source(source_id) => {
                highlighted_sources.insert(source_id.clone());
                let Some(source) = self.sources.iter().find(|item| &item.id == source_id) else {
                    return FlowTrace {
                        summary: format!("Unknown source '{source_id}'"),
                        highlighted_sources,
                        highlighted_mixes,
                        highlighted_sends,
                        highlighted_outputs,
                        steps,
                    };
                };
                steps.push(format!(
                    "1. Input '{}' ({:.0}% trim{})",
                    source.name,
                    source.level * 100.0,
                    if source.muted { ", muted" } else { "" }
                ));
                if !source.processing.is_empty() {
                    steps.push(format!("2. Processing: {}", source.processing.join(", ")));
                } else {
                    steps.push("2. Processing: dry passthrough (no active effects)".into());
                }
                for issue in &source.issues {
                    steps.push(format!("   Issue: {issue}"));
                }
                for send in self.sends.iter().filter(|send| &send.source == source_id) {
                    if send.passing_audio || send.level > 0.0 || !send.muted {
                        highlighted_mixes.insert(send.mix.clone());
                        highlighted_sends.insert((send.source.clone(), send.mix.clone()));
                        for output in self.outputs.iter().filter(|out| out.mix == send.mix) {
                            highlighted_outputs.insert((output.mix.clone(), output.choice.clone()));
                        }
                    }
                    steps.push(format!("3. → Mix '{}': {}", send.mix, send.explanation));
                }
                format!("Signal trace for source '{}'", source.name)
            }
            FlowSelection::Mix(mix_id) => {
                highlighted_mixes.insert(mix_id.clone());
                let Some(mix) = self.mixes.iter().find(|item| &item.id == mix_id) else {
                    return FlowTrace {
                        summary: format!("Unknown mix '{mix_id}'"),
                        highlighted_sources,
                        highlighted_mixes,
                        highlighted_sends,
                        highlighted_outputs,
                        steps,
                    };
                };
                for send in self.sends.iter().filter(|send| &send.mix == mix_id) {
                    if send.passing_audio || send.level > 0.0 || !send.muted {
                        highlighted_sources.insert(send.source.clone());
                        highlighted_sends.insert((send.source.clone(), send.mix.clone()));
                        steps.push(format!("← Source '{}': {}", send.source, send.explanation));
                    }
                }
                steps.push(format!(
                    "Mix '{}' master: {:.0}%{} (capture '{}')",
                    mix.name,
                    mix.level * 100.0,
                    if mix.muted { ", muted" } else { "" },
                    mix.capture_node
                ));
                for issue in &mix.issues {
                    steps.push(format!("   Issue: {issue}"));
                }
                for output in self.outputs.iter().filter(|out| &out.mix == mix_id) {
                    highlighted_outputs.insert((output.mix.clone(), output.choice.clone()));
                    steps.push(format!(
                        "→ Output '{}': {}",
                        output.label, output.explanation
                    ));
                }
                format!("Signal trace for mix '{}'", mix.name)
            }
            FlowSelection::Output(mix_id, choice) => {
                highlighted_mixes.insert(mix_id.clone());
                highlighted_outputs.insert((mix_id.clone(), choice.clone()));
                for send in self.sends.iter().filter(|send| &send.mix == mix_id) {
                    if send.passing_audio || send.level > 0.0 || !send.muted {
                        highlighted_sources.insert(send.source.clone());
                        highlighted_sends.insert((send.source.clone(), send.mix.clone()));
                        steps.push(format!(
                            "Source '{}' → '{}': {}",
                            send.source, send.mix, send.explanation
                        ));
                    }
                }
                if let Some(mix) = self.mixes.iter().find(|item| &item.id == mix_id) {
                    steps.push(format!(
                        "Mix '{}' master: {:.0}%{}",
                        mix.name,
                        mix.level * 100.0,
                        if mix.muted { " (muted)" } else { "" }
                    ));
                }
                if let Some(output) = self
                    .outputs
                    .iter()
                    .find(|out| &out.mix == mix_id && &out.choice == choice)
                {
                    steps.push(format!("Output '{}': {}", output.label, output.explanation));
                    format!("Signal trace for output '{}'", output.label)
                } else {
                    format!("Output '{choice}' on mix '{mix_id}'")
                }
            }
        };

        FlowTrace {
            summary,
            highlighted_sources,
            highlighted_mixes,
            highlighted_sends,
            highlighted_outputs,
            steps,
        }
    }
}

fn bound_unit_for_source(
    source: &Source,
    snapshot: &AppSnapshot,
    connected_units: &[ConnectedIdentity<'_>],
) -> Option<UnitId> {
    if source.kind != SourceKind::Device {
        return None;
    }
    let mut matches = snapshot
        .captures
        .iter()
        .filter(|capture| capture.node_name == source.node_name);
    let capture = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let serial = capture
        .properties
        .get("device.serial")
        .and_then(serde_json::Value::as_str)?;
    device_for_capture(serial, connected_units)
}

fn unit_direct_monitoring_active(unit: &UnitSnapshot) -> bool {
    let profile = unit.id.profile.profile();
    if !profile.has_monitor_mix() || profile.mix_max == 0 {
        return false;
    }
    unit.state
        .known()
        .and_then(|state| state.monitor_mix)
        .is_some_and(|raw| raw < profile.mix_max)
}

fn output_matches_unit(
    output: &OutputSnapshot,
    unit: &UnitSnapshot,
    connected_units: &[ConnectedIdentity<'_>],
) -> bool {
    if let Some(serial) = output
        .properties
        .get("device.serial")
        .and_then(serde_json::Value::as_str)
    {
        return device_for_capture(serial, connected_units) == Some(unit.id);
    }
    output.is_wave && !unit.info.serial.is_empty() && output.node_name.contains(&unit.info.serial)
}

fn describe_processing(
    source: &Source,
    fx: Option<&FxSettings>,
    unit: Option<&UnitSnapshot>,
) -> Vec<String> {
    let mut active = Vec::new();
    if let Some(fx) = fx {
        if fx.lowcut > 0 {
            active.push(format!("Low cut {} Hz", fx.lowcut));
        }
        if fx.gate {
            active.push("Gate".into());
        }
        if fx.comp {
            active.push("Compressor".into());
        }
        if fx.eq_low != 0.0 || fx.eq_mid != 0.0 || fx.eq_high != 0.0 {
            active.push("3-band EQ".into());
        }
        if fx.delay_ms > 0.0 {
            active.push(format!("Delay {:.0} ms", fx.delay_ms));
        }
        if fx.clipguard {
            active.push("Clip Guard".into());
        }
        if fx.mono {
            active.push("Mono".into());
        }
    }
    if !source.plugins.is_empty() {
        let enabled = source
            .plugins
            .iter()
            .filter(|plugin| !plugin.bypassed)
            .count();
        active.push(format!(
            "VST3 plugins: {enabled}/{} active",
            source.plugins.len()
        ));
    }
    if let Some(state) = unit.and_then(|unit| unit.state.known()) {
        let mut hw = Vec::new();
        if state.low_cut == Some(true) {
            hw.push("Low cut");
        }
        if state.expander == Some(true) {
            hw.push("Expander");
        }
        if state.voice_tune == Some(true) {
            hw.push("Voice Tune");
        }
        if state.compressor == Some(true) {
            hw.push("Compressor");
        }
        if state.hardware_eq.as_ref().is_some_and(|eq| eq.enabled) {
            hw.push("Hardware EQ");
        }
        if state.hardware_clipguard == Some(true) {
            hw.push("Hardware Clipguard");
        }
        if !hw.is_empty() {
            active.push(format!("Device DSP: {}", hw.join(", ")));
        }
    }
    active
}
