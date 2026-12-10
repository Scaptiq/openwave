//! Interactive signal-flow analysis and routing/mute/double-monitoring explanations.
use std::collections::{HashMap, HashSet};

use crate::{
    effects::FxSettings,
    model::{
        AppSnapshot, CaptureSnapshot, LevelState, MixId, NodeIdentity, OutputSnapshot,
        RecordingClient, Source, SourceId, SourceKind, UnitId, UnitSnapshot,
    },
    protocol::{ConnectedIdentity, device_for_capture},
    routing::{
        OutputDecision, SilentOutput, claim_streams, mix_capture_name, resolve_mix_outputs,
        resolve_output_with_wave, source_sink_name,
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
    Input(InputId),
    Source(SourceId),
    Mix(MixId),
    Output(MixId, String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InputId {
    Capture(NodeIdentity),
    Application(NodeIdentity),
    Soundboard(NodeIdentity),
    WaveCast(NodeIdentity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Capture,
    Application,
    Soundboard,
    WaveCast,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputChannel {
    pub id: SourceId,
    pub name: String,
    /// False for an app matched to a channel whose graph move is still pending.
    pub observed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFlow {
    pub id: InputId,
    pub name: String,
    pub kind: InputKind,
    pub channels: Vec<InputChannel>,
    pub status: FlowStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowIssueKind {
    DisconnectedInput,
    AmbiguousInput,
    InputMuted,
    SourceMuted,
    HardwareMuted,
    SourceTrimZero,
    SourceUnrouted,
    SendMuted,
    PluginError,
    MixMuted,
    MixVolumeZero,
    OutputUnavailable,
    OutputMuted,
    DoubleMonitoring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowIssue {
    pub target: FlowSelection,
    pub label: String,
    pub kind: FlowIssueKind,
}

impl FlowIssue {
    fn new(target: FlowSelection, label: &str, kind: FlowIssueKind) -> Self {
        Self {
            target,
            label: label.to_owned(),
            kind,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceFlow {
    pub id: SourceId,
    pub name: String,
    pub kind: SourceKind,
    pub group: String,
    pub level: f64,
    pub muted: bool,
    pub capture_muted: bool,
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
    pub kind: OutputKind,
    pub double_monitoring: bool,
    pub status: FlowStatus,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputKind {
    Monitor,
    Recording { clients: Vec<RecordingClient> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioFlowGraph {
    pub inputs: Vec<InputFlow>,
    pub sources: Vec<SourceFlow>,
    pub mixes: Vec<MixFlow>,
    pub sends: Vec<SendFlow>,
    pub outputs: Vec<OutputFlow>,
    pub issues: Vec<FlowIssue>,
    pub double_monitoring_warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowTrace {
    pub summary: String,
    pub highlighted_inputs: HashSet<InputId>,
    pub highlighted_sources: HashSet<SourceId>,
    pub highlighted_mixes: HashSet<MixId>,
    pub highlighted_sends: HashSet<(SourceId, MixId)>,
    pub highlighted_outputs: HashSet<(MixId, String)>,
    pub steps: Vec<String>,
}

fn input_flows(
    snapshot: &AppSnapshot,
    captures_by_name: &HashMap<&str, Option<&CaptureSnapshot>>,
) -> Vec<InputFlow> {
    let sources = &snapshot.desired.sources;
    let mut device_channels: HashMap<&str, Vec<InputChannel>> = HashMap::new();
    for (id, source) in sources
        .iter()
        .filter(|(_, source)| source.kind == SourceKind::Device)
    {
        device_channels
            .entry(source.node_name.as_str())
            .or_default()
            .push(InputChannel {
                id: id.clone(),
                name: source.name.clone(),
                observed: true,
            });
    }
    let mut inputs = Vec::new();
    let mut seen = HashSet::new();
    for capture in snapshot
        .captures
        .iter()
        .filter(|capture| seen.insert(capture.identity.clone()))
    {
        // The mixer will not bind a device channel by an ambiguous node name.
        let channels = if captures_by_name[capture.node_name.as_str()].is_some() {
            device_channels
                .get(capture.node_name.as_str())
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let status = if capture.muted.known() == Some(&true) {
            FlowStatus::Muted
        } else if channels.is_empty() {
            FlowStatus::Idle
        } else {
            FlowStatus::Active
        };
        inputs.push(InputFlow {
            id: InputId::Capture(capture.identity.clone()),
            name: capture.name.clone(),
            kind: InputKind::Capture,
            channels,
            status,
        });
    }

    let claims = claim_streams(sources, &snapshot.streams);
    let owners: HashMap<_, _> = claims
        .iter()
        .flat_map(|(id, streams)| streams.iter().map(move |identity| (identity, id)))
        .collect();
    seen.clear();
    for stream in snapshot
        .streams
        .iter()
        .filter(|stream| seen.insert(stream.identity.clone()))
    {
        let channel = owners.get(&stream.identity).and_then(|id| {
            let source = sources.get(*id)?;
            Some(InputChannel {
                id: (*id).clone(),
                name: source.name.clone(),
                observed: stream.sink.as_deref() == Some(source_sink_name(id).as_str()),
            })
        });
        let status = if channel.as_ref().is_some_and(|channel| channel.observed) {
            FlowStatus::Active
        } else {
            FlowStatus::Idle
        };
        let name = if stream.app_name.trim().is_empty() {
            stream.node_name.clone()
        } else {
            stream.app_name.clone()
        };
        inputs.push(InputFlow {
            id: InputId::Application(stream.identity.clone()),
            name,
            kind: InputKind::Application,
            channels: channel.into_iter().collect(),
            status,
        });
    }

    if let Some(node) = &snapshot.soundboard_output
        && let Some(id) = snapshot
            .soundboard
            .known()
            .and_then(|library| library.output_source.as_ref())
        && let Some(source) = sources.get(id).filter(|source| source.accepts_soundboard())
    {
        inputs.push(InputFlow {
            id: InputId::Soundboard(node.clone()),
            name: "Soundboard".into(),
            kind: InputKind::Soundboard,
            channels: vec![InputChannel {
                id: id.clone(),
                name: source.name.clone(),
                observed: true,
            }],
            status: if snapshot.soundboard_voices > 0 {
                FlowStatus::Active
            } else {
                FlowStatus::Idle
            },
        });
    }
    if let Some(routes) = &snapshot.wavecast_routes {
        for (id, node) in &routes.inputs {
            if let Some(source) = sources.get(id).filter(|source| source.is_wavecast_input()) {
                inputs.push(InputFlow {
                    id: InputId::WaveCast(node.clone()),
                    name: format!("Wave Cast · {}", source.name),
                    kind: InputKind::WaveCast,
                    channels: vec![InputChannel {
                        id: id.clone(),
                        name: source.name.clone(),
                        observed: true,
                    }],
                    // This witnesses the local receive input, independent of the remote peer.
                    status: FlowStatus::Idle,
                });
            }
        }
    }
    inputs.sort_by_key(|input| input.channels.is_empty());
    inputs
}

impl AudioFlowGraph {
    /// Inspect an `AppSnapshot` and compute end-to-end signal paths, mute/routing
    /// explanations, and hardware/software double-monitoring warnings.
    pub fn analyze(snapshot: &AppSnapshot) -> Self {
        let mut captures_by_name = HashMap::new();
        for capture in snapshot.captures.iter() {
            captures_by_name
                .entry(capture.node_name.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(capture));
        }
        let inputs = input_flows(snapshot, &captures_by_name);
        let mut source_input_counts = HashMap::new();
        for input in &inputs {
            for channel in &input.channels {
                let (live, pending) = source_input_counts
                    .entry(channel.id.clone())
                    .or_insert((0, 0));
                if !channel.observed {
                    *pending += 1;
                } else if input.kind == InputKind::Capture || input.status == FlowStatus::Active {
                    *live += 1;
                }
            }
        }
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
        let mut flow_issues = Vec::new();

        for (id, source) in &snapshot.desired.sources {
            let capture_binding = (source.kind == SourceKind::Device)
                .then(|| captures_by_name.get(source.node_name.as_str()))
                .flatten();
            let capture = capture_binding.copied().flatten();
            let ambiguous = capture_binding.is_some_and(Option::is_none);
            let capture_muted = capture.and_then(|capture| capture.muted.known()) == Some(&true);
            let (live_inputs, pending_inputs) =
                source_input_counts.get(id).copied().unwrap_or_default();
            let bound_unit = capture
                .and_then(|capture| capture.properties.get("device.serial"))
                .and_then(serde_json::Value::as_str)
                .and_then(|serial| device_for_capture(serial, &connected_units));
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
            let mut issue = |kind, explanation: String| {
                flow_issues.push(FlowIssue::new(
                    FlowSelection::Source(id.clone()),
                    &source.name,
                    kind,
                ));
                issues.push(explanation);
            };
            if ambiguous {
                issue(
                    FlowIssueKind::AmbiguousInput,
                    format!("More than one capture device uses '{}'.", source.node_name),
                );
            } else if live_inputs == 0 {
                match source.kind {
                    SourceKind::Device => issue(
                        FlowIssueKind::DisconnectedInput,
                        format!(
                            "Capture device '{}' ({}) is disconnected.",
                            source.name, source.node_name
                        ),
                    ),
                    // A configured application may simply be closed or silent.
                    SourceKind::App => {}
                }
            }
            if source.muted {
                let explanation = if !source.group.is_empty() {
                    format!("Source is muted (exclusivity group '{}').", source.group)
                } else {
                    "Source is muted in OpenWave.".into()
                };
                issue(FlowIssueKind::SourceMuted, explanation);
            }
            if hardware_muted == Some(true) {
                issue(
                    FlowIssueKind::HardwareMuted,
                    "Hardware unit is muted on the device.".into(),
                );
            }
            if capture_muted {
                issue(
                    FlowIssueKind::InputMuted,
                    "The system capture input is muted.".into(),
                );
            }
            if source.level <= 0.0 {
                issue(
                    FlowIssueKind::SourceTrimZero,
                    "Source trim fader is at 0%.".into(),
                );
            }
            if let Some(error) = &plugin_error {
                issue(
                    FlowIssueKind::PluginError,
                    format!("Plugin worker error: {error}"),
                );
            }
            if pending_inputs > 0 {
                issues.push("Waiting for the assigned application input route.".into());
            } else if live_inputs == 0
                && source.kind == SourceKind::App
                && !source.is_wavecast_input()
            {
                issues.push(format!(
                    "No active audio stream currently matches '{}'.",
                    source.name
                ));
            }

            let status = if plugin_error.is_some() || ambiguous {
                FlowStatus::Error
            } else if source.muted || capture_muted || hardware_muted == Some(true) {
                FlowStatus::Muted
            } else if live_inputs == 0 || source.level <= 0.0 {
                FlowStatus::Idle
            } else {
                FlowStatus::Active
            };

            sources.push(SourceFlow {
                id: id.clone(),
                name: source.name.clone(),
                kind: source.kind,
                group: source.group.clone(),
                level: source.level,
                muted: source.muted,
                capture_muted,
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

        for source in &mut sources {
            let source_id = &source.id;
            let has_input = source.live_inputs > 0;
            let src_passing = has_input
                && !source.muted
                && !source.capture_muted
                && source.hardware_muted != Some(true)
                && source.level > 0.0;
            let src_unit = source
                .bound_unit
                .and_then(|unit_id| unit_by_id.get(&unit_id).copied());
            let mut routed = false;

            for (mix_id, mix) in &snapshot.desired.mixes {
                let key = format!("{source_id}.{mix_id}");
                let in_mix = snapshot.pending_cells.contains_key(&key)
                    || snapshot.desired.matrix.cells.contains_key(&key);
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
                let enabled = !cell.muted && cell.volume > 0.0;
                // Like Wave Link, a send is routed while it is in the mix,
                // whatever its level; a muted send gets its own issue.
                routed |= in_mix;
                if in_mix && cell.muted && !source.muted {
                    flow_issues.push(FlowIssue::new(
                        FlowSelection::Source(source.id.clone()),
                        &format!("{} → {}", source.name, mix.name),
                        FlowIssueKind::SendMuted,
                    ));
                }
                let cell_passing = src_passing && enabled;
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
                if !has_input {
                    reasons.push("Waiting for live input signal".into());
                }
                if source.capture_muted {
                    reasons.push("The system capture input is muted".into());
                }
                if source.muted {
                    reasons.push("Source is muted".into());
                }
                if source.hardware_muted == Some(true) {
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
                } else if cell.muted
                    || source.muted
                    || source.capture_muted
                    || source.hardware_muted == Some(true)
                {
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
            if !routed {
                flow_issues.push(FlowIssue::new(
                    FlowSelection::Source(source.id.clone()),
                    &source.name,
                    FlowIssueKind::SourceUnrouted,
                ));
                source.issues.push("This channel is in no mix.".into());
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
                flow_issues.push(FlowIssue::new(
                    FlowSelection::Mix(mix_id.clone()),
                    &mix.name,
                    FlowIssueKind::MixMuted,
                ));
            }
            if master.volume <= 0.0 {
                mix_issues.push("Mix master volume is 0%.".into());
                flow_issues.push(FlowIssue::new(
                    FlowSelection::Mix(mix_id.clone()),
                    &mix.name,
                    FlowIssueKind::MixVolumeZero,
                ));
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

            let publication = snapshot
                .wavecast_routes
                .as_ref()
                .and_then(|routes| routes.publications.get(mix_id));
            let entries = mix_resolved_outputs
                .get(mix_id)
                .cloned()
                .unwrap_or_default();
            for (choice, assigned) in entries {
                if choice == "none" && publication.is_some() {
                    continue;
                }
                let is_double = output_double_monitored.contains(&(mix_id.clone(), choice.clone()));
                let (resolved_node, label, mut status, mut explanation) = if let Some(output) =
                    assigned
                {
                    let (status, explanation) = if master.muted {
                        (
                            FlowStatus::Muted,
                            format!(
                                "Output '{}' is silent because '{}' master is muted.",
                                output.name, mix.name
                            ),
                        )
                    } else if output.muted {
                        // Like Wave Link, a muted output device is its own issue.
                        flow_issues.push(FlowIssue::new(
                            FlowSelection::Output(mix_id.clone(), choice.clone()),
                            &format!("{} → {}", mix.name, output.name),
                            FlowIssueKind::OutputMuted,
                        ));
                        (
                            FlowStatus::Muted,
                            format!("Output device '{}' is muted.", output.name),
                        )
                    } else if master.volume <= 0.0 {
                        (
                            FlowStatus::Idle,
                            format!(
                                "Output '{}' is silent because '{}' master volume is 0%.",
                                output.name, mix.name
                            ),
                        )
                    } else if active_sends == 0 {
                        (
                            FlowStatus::Idle,
                            format!(
                                "Output '{}' is connected, but no active sources feed '{}'.",
                                output.name, mix.name
                            ),
                        )
                    } else {
                        (
                            FlowStatus::Active,
                            if choice == "auto" {
                                format!("Automatic selected '{}'", output.name)
                            } else if smart_switch_active {
                                format!("Smart Switch routed to '{}'", output.name)
                            } else {
                                format!("Monitoring on '{}'", output.name)
                            },
                        )
                    };
                    (
                        Some(output.node_name.clone()),
                        output.name.clone(),
                        status,
                        explanation,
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
                            "Mix monitoring is set to Not monitored.".into(),
                        ),
                        Ok(OutputDecision::Silent(SilentOutput::MissingExplicit)) => (
                            None,
                            format!("{choice} (disconnected)"),
                            FlowStatus::Warning,
                            format!(
                                "Selected output '{choice}' is disconnected. This monitoring route is silent."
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
                                "Multiple outputs share name '{choice}'. This monitoring route is silent."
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
                    flow_issues.push(FlowIssue::new(
                        FlowSelection::Output(mix_id.clone(), choice.clone()),
                        &format!("{} → {label}", mix.name),
                        FlowIssueKind::DoubleMonitoring,
                    ));
                } else if matches!(status, FlowStatus::Warning | FlowStatus::Error) {
                    flow_issues.push(FlowIssue::new(
                        FlowSelection::Output(mix_id.clone(), choice.clone()),
                        &format!("{} → {choice}", mix.name),
                        FlowIssueKind::OutputUnavailable,
                    ));
                }
                outputs.push(OutputFlow {
                    mix: mix_id.clone(),
                    choice,
                    resolved_node,
                    label,
                    kind: OutputKind::Monitor,
                    double_monitoring: is_double,
                    status,
                    explanation,
                });
            }
            if let Some(publication) = publication {
                let clients = snapshot
                    .recording_clients
                    .get(mix_id)
                    .cloned()
                    .unwrap_or_default();
                let capture_node = mix_capture_name(mix_id);
                let recording = if clients.is_empty() {
                    "No connected apps".to_owned()
                } else {
                    format!(
                        "Connected apps: {}",
                        clients
                            .iter()
                            .map(|client| client.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let status = if mix_status == FlowStatus::Muted {
                    FlowStatus::Muted
                } else if clients.is_empty() {
                    FlowStatus::Idle
                } else {
                    mix_status
                };
                outputs.push(OutputFlow {
                    mix: mix_id.clone(),
                    choice: format!(
                        "openwave_recording:{}:{}",
                        publication.server_cookie, publication.object_serial
                    ),
                    resolved_node: Some(capture_node.clone()),
                    label: "Recording output".into(),
                    kind: OutputKind::Recording { clients },
                    double_monitoring: false,
                    status,
                    explanation: format!("{capture_node} · {recording}"),
                });
            }
        }

        Self {
            inputs,
            sources,
            mixes,
            sends,
            outputs,
            issues: flow_issues,
            double_monitoring_warnings,
        }
    }

    /// Trace the related inputs and routes without changing mixer settings.
    pub fn trace(&self, selection: &FlowSelection) -> FlowTrace {
        let mut trace = FlowTrace::default();
        trace.summary = match selection {
            FlowSelection::Input(id) => {
                let Some(input) = self.inputs.iter().find(|input| &input.id == id) else {
                    trace.summary = "Unknown input".into();
                    return trace;
                };
                trace.highlighted_inputs.insert(id.clone());
                if input.channels.is_empty() {
                    trace
                        .steps
                        .push("No OpenWave channel is assigned to this input.".into());
                }
                for channel in &input.channels {
                    if channel.observed {
                        trace.steps.push(format!(
                            "Input '{}' → Channel '{}'",
                            input.name, channel.name
                        ));
                        self.trace_channel(&channel.id, &mut trace);
                    } else {
                        trace.steps.push(format!(
                            "Channel '{}' is assigned, but its input route is not active yet.",
                            channel.name
                        ));
                    }
                }
                self.trace_channel_outputs(&mut trace);
                format!("Signal trace for input '{}'", input.name)
            }
            FlowSelection::Source(source_id) => {
                let Some(source) = self.trace_channel(source_id, &mut trace) else {
                    trace.summary = format!("Unknown source '{source_id}'");
                    return trace;
                };
                self.trace_channel_outputs(&mut trace);
                format!("Signal trace for source '{}'", source.name)
            }
            FlowSelection::Mix(mix_id) => {
                let Some(mix) = self.mixes.iter().find(|item| &item.id == mix_id) else {
                    trace.summary = format!("Unknown mix '{mix_id}'");
                    return trace;
                };
                trace.highlighted_mixes.insert(mix_id.clone());
                self.trace_mix_inputs(mix_id, &mut trace);
                trace.steps.push(format!(
                    "Mix '{}' master: {:.0}%{} (capture '{}')",
                    mix.name,
                    mix.level * 100.0,
                    if mix.muted { ", muted" } else { "" },
                    mix.capture_node
                ));
                for issue in &mix.issues {
                    trace.steps.push(format!("Issue: {issue}"));
                }
                self.trace_channel_outputs(&mut trace);
                format!("Signal trace for mix '{}'", mix.name)
            }
            FlowSelection::Output(mix_id, choice) => {
                let Some(output) = self
                    .outputs
                    .iter()
                    .find(|out| &out.mix == mix_id && &out.choice == choice)
                else {
                    trace.summary = format!("Unknown output '{choice}'");
                    return trace;
                };
                trace.highlighted_mixes.insert(mix_id.clone());
                trace
                    .highlighted_outputs
                    .insert((mix_id.clone(), choice.clone()));
                self.trace_mix_inputs(mix_id, &mut trace);
                if let Some(mix) = self.mixes.iter().find(|item| &item.id == mix_id) {
                    trace.steps.push(format!(
                        "Mix '{}' master: {:.0}%{}",
                        mix.name,
                        mix.level * 100.0,
                        if mix.muted { " (muted)" } else { "" }
                    ));
                }
                trace
                    .steps
                    .push(format!("Output '{}': {}", output.label, output.explanation));
                format!("Signal trace for output '{}'", output.label)
            }
        };
        if !matches!(selection, FlowSelection::Input(_)) {
            // Reverse tracing reveals the inputs actually feeding the traced
            // channels. Starting at one input never selects its siblings.
            let mut steps = Vec::new();
            for input in &self.inputs {
                for channel in input.channels.iter().filter(|channel| {
                    channel.observed && trace.highlighted_sources.contains(&channel.id)
                }) {
                    trace.highlighted_inputs.insert(input.id.clone());
                    steps.push(format!(
                        "Input '{}' → Channel '{}'",
                        input.name, channel.name
                    ));
                }
            }
            steps.append(&mut trace.steps);
            trace.steps = steps;
        }
        trace
    }

    fn trace_channel<'a>(&'a self, id: &SourceId, trace: &mut FlowTrace) -> Option<&'a SourceFlow> {
        let source = self.sources.iter().find(|source| &source.id == id)?;
        trace.highlighted_sources.insert(id.clone());
        trace.steps.push(format!(
            "Channel '{}' ({:.0}% trim{})",
            source.name,
            source.level * 100.0,
            if source.muted { ", muted" } else { "" }
        ));
        if !source.processing.is_empty() {
            trace
                .steps
                .push(format!("Processing: {}", source.processing.join(", ")));
        }
        for issue in &source.issues {
            trace.steps.push(format!("Issue: {issue}"));
        }
        for send in self.sends.iter().filter(|send| &send.source == id) {
            if send.level > 0.0 {
                trace.highlighted_mixes.insert(send.mix.clone());
                trace
                    .highlighted_sends
                    .insert((send.source.clone(), send.mix.clone()));
                let name = self
                    .mixes
                    .iter()
                    .find(|mix| mix.id == send.mix)
                    .map_or_else(|| send.mix.as_str(), |mix| mix.name.as_str());
                trace
                    .steps
                    .push(format!("→ Mix '{}': {}", name, send.explanation));
            }
        }
        Some(source)
    }

    fn trace_mix_inputs(&self, mix: &MixId, trace: &mut FlowTrace) {
        for send in self.sends.iter().filter(|send| &send.mix == mix) {
            if send.level > 0.0 {
                trace.highlighted_sources.insert(send.source.clone());
                trace
                    .highlighted_sends
                    .insert((send.source.clone(), send.mix.clone()));
                let name = self
                    .sources
                    .iter()
                    .find(|source| source.id == send.source)
                    .map_or_else(|| send.source.as_str(), |source| source.name.as_str());
                trace
                    .steps
                    .push(format!("← Channel '{}': {}", name, send.explanation));
            }
        }
    }

    fn trace_channel_outputs(&self, trace: &mut FlowTrace) {
        for output in &self.outputs {
            if trace.highlighted_mixes.contains(&output.mix) {
                trace
                    .highlighted_outputs
                    .insert((output.mix.clone(), output.choice.clone()));
                trace.steps.push(format!(
                    "→ Output '{}': {}",
                    output.label, output.explanation
                ));
            }
        }
    }
}

fn unit_direct_monitoring_active(unit: &UnitSnapshot) -> bool {
    let profile = unit.id.profile.profile();
    if !profile.has_monitor_mix() || profile.mix_max == 0 {
        return false;
    }
    unit.state
        .known()
        .and_then(|state| state.monitor_mix)
        .is_some_and(|raw| {
            if profile.monitor_raw_is_mic_share() {
                raw > 0
            } else {
                raw < profile.mix_max
            }
        })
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
