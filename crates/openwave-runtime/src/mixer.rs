//! Single-owner PipeWire reconciliation. Only stop may retry cleanup on its caller.
use crate::{
    meter::{CaptureReadiness, MeterTarget},
    paths::RuntimePaths,
    process::{CommandRunner, OwnedChild},
};
use indexmap::IndexMap;
use openwave_core::{
    effects,
    model::*,
    plugins::PluginEntry,
    routing::{self, NormalizedMatcher, NormalizedStream, OutputDecision},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    os::unix::net::UnixStream,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process::Stdio,
    sync::{Arc, Condvar, Mutex, atomic::AtomicBool, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const MIN_GRAPH_POLL_IDLE: Duration = Duration::from_millis(150);
const FX_RETRY: Duration = Duration::from_secs(5);
const CLEANUP_ATTEMPTS: usize = 3;
const CLEANUP_SETTLE: Duration = Duration::from_millis(100);
mod graph_trace;
mod plugins;
use graph_trace::{CycleTiming, GraphFailure, GraphOutcome, GraphTrace};
pub use plugins::LivePluginSession;
// A full pass samples both PipeWire and PulseAudio. A held dial retunes routes
// in place, then the verifying pass waits for it to settle.
const RETUNE_SETTLE: Duration = Duration::from_millis(250);
// Verify new MicrophoneFX nodes and links promptly after an actual graph change.
// Idle or failing devices keep the ordinary mixer poll interval.
const MICROPHONE_CHECK_DELAY: Duration = Duration::from_millis(150);
fn graph_poll_delay(interval: Duration, sample_age: Duration) -> Duration {
    interval
        .saturating_sub(sample_age)
        .max(MIN_GRAPH_POLL_IDLE.min(interval))
}

#[cfg(test)]
mod graph_poll_tests {
    use super::*;

    #[test]
    fn successful_polls_account_for_sample_age_with_a_bounded_idle() {
        assert_eq!(
            graph_poll_delay(POLL_INTERVAL, Duration::ZERO),
            POLL_INTERVAL
        );
        assert_eq!(
            graph_poll_delay(POLL_INTERVAL, Duration::from_millis(200)),
            Duration::from_millis(800)
        );
        for sample_age in [Duration::from_millis(950), Duration::from_secs(3)] {
            assert_eq!(
                graph_poll_delay(POLL_INTERVAL, sample_age),
                MIN_GRAPH_POLL_IDLE
            );
        }
        let short_interval = Duration::from_millis(25);
        assert_eq!(
            graph_poll_delay(short_interval, Duration::from_secs(1)),
            short_interval
        );
    }

    #[test]
    fn wave_cast_routes_require_a_known_current_graph_but_keep_independent_errors() {
        let publication = MixId::new("personal").unwrap();
        let cast = SourceId::new("cast_input").unwrap();
        let app = SourceId::new("other_app").unwrap();
        let identity = |serial: u32| NodeIdentity {
            server_cookie: 12,
            object_serial: serial.to_string(),
        };
        let mut desired = DesiredState::default();
        desired
            .sources
            .insert(cast.clone(), Source::wavecast_input("Cast".into()));
        desired
            .sources
            .insert(app.clone(), Source::new("App".into(), SourceKind::App));
        let sampled = Instant::now() - Duration::from_secs(2);
        let mut observation = MixerObservation {
            observation: Observation::Known(()),
            observed_at: sampled,
            revision: 3,
            errors: vec![issue("other_mix", "optional monitor output disappeared")],
            mix_publications: [(publication.clone(), identity(20))].into_iter().collect(),
            source_inputs: [(cast.clone(), identity(21)), (app, identity(22))]
                .into_iter()
                .collect(),
            ..Default::default()
        };

        assert!(observation.take_wavecast_routes(&desired, 4).is_none());
        let mut unavailable_graph = observation.clone();
        unavailable_graph.observation = Observation::Unknown(unavailable("PipeWire unavailable"));
        assert!(
            unavailable_graph
                .take_wavecast_routes(&desired, 3)
                .is_none()
        );

        let routes = observation.take_wavecast_routes(&desired, 3).unwrap();
        assert_eq!(routes.observed_at, sampled);
        assert_eq!(
            routes.publications,
            [(publication, identity(20))]
                .into_iter()
                .collect::<IndexMap<_, _>>()
        );
        assert_eq!(
            routes.inputs,
            [(cast, identity(21))]
                .into_iter()
                .collect::<IndexMap<_, _>>()
        );
        assert_eq!(observation.errors.len(), 1);
        assert_eq!(observation.source_inputs.len(), 2);
    }
}
fn unavailable(message: impl Into<String>) -> OperationError {
    OperationError::new(ErrorCode::Unavailable, message)
}
fn identity_error(message: impl Into<String>) -> OperationError {
    OperationError::new(ErrorCode::Identity, message)
}
fn issue(target: impl Into<String>, error: impl std::fmt::Display) -> OperationIssue {
    OperationIssue {
        target: target.into(),
        message: error.to_string(),
    }
}
fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}
/// Owner tokens of runtime sinks created by this user's OpenWave processes.
fn owner_ledger() -> Result<std::path::PathBuf> {
    Ok(crate::paths::state_dir()?.join("sink-owners"))
}
/// Keeps the newest tokens only; older sinks were unloaded or are long gone.
fn remember_owner(owner: &str) -> Result<()> {
    const KEPT: usize = 64;
    let path = owner_ledger()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let ledger = std::fs::read_to_string(&path).unwrap_or_default();
    let mut tokens: Vec<&str> = ledger.lines().filter(|line| !line.is_empty()).collect();
    tokens.push(owner);
    let start = tokens.len().saturating_sub(KEPT);
    let mut content = tokens[start..].join("\n");
    content.push('\n');
    crate::service::atomic_write(&path, &content)
}
/// Media class of application channels. pipewire-pulse lists only
/// `Audio/Sink` nodes, so other programs never offer these as outputs, while
/// OpenWave still links their ports and WirePlumber still targets them.
pub const HIDDEN_SINK_CLASS: &str = "Audio/Sink/Internal";

fn is_hidden_sink(node: &GraphNode) -> bool {
    node.properties.get("media.class").and_then(Value::as_str) == Some(HIDDEN_SINK_CLASS)
}

/// The hidden channel a stream node's output ports are linked to.
fn hidden_peer(graph: &GraphSnapshot, stream: u32) -> Option<String> {
    let outputs: HashSet<u32> = graph
        .ports
        .iter()
        .filter(|port| port.node == stream && port.output)
        .map(|port| port.id)
        .collect();
    let mut peers = graph
        .links
        .iter()
        .filter(|(output, _)| outputs.contains(output))
        .filter_map(|(_, input)| graph.ports.iter().find(|port| port.id == *input))
        .filter_map(|port| graph.nodes.iter().find(|node| node.id == port.node))
        .filter(|node| is_hidden_sink(node))
        .map(|node| node.name.clone());
    let peer = peers.next()?;
    peers.all(|other| other == peer).then_some(peer)
}

fn number(value: Option<&Value>) -> Option<u32> {
    value.and_then(|v| {
        v.as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .or_else(|| v.as_str()?.parse().ok())
    })
}
fn required_number(value: Option<&Value>, label: &str) -> Result<u32> {
    number(value).ok_or_else(|| unavailable(format!("Malformed graph: missing {label}")))
}
fn required_text(value: Option<&Value>, label: &str) -> Result<String> {
    text(value)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| unavailable(format!("Malformed graph: missing {label}")))
}
fn wave_name(name: &str) -> bool {
    name.contains("Elgato_Wave_") || name.contains("Elgato_XLR_Dock")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureBinding {
    pub epoch: u64,
    pub owners: Vec<SourceId>,
}
fn same_binding(left: &CaptureBinding, right: &CaptureBinding) -> bool {
    left.epoch == right.epoch
        && left.owners.len() == right.owners.len()
        && left.owners.iter().all(|owner| right.owners.contains(owner))
}
#[derive(Clone, Debug)]
pub struct MixerObservation {
    pub observation: Observation<()>,
    /// Clock when the graph query began, rather than when a queued observation
    /// was later consumed by the controller.
    pub observed_at: Instant,
    pub captures: Vec<CaptureSnapshot>,
    pub streams: Vec<StreamSnapshot>,
    pub outputs: Vec<OutputSnapshot>,
    pub default_sink: Option<String>,
    pub meter_targets: Vec<MeterTarget>,
    pub errors: Vec<OperationIssue>,
    pub mix_identities: IndexMap<MixId, NodeIdentity>,
    /// Proven post-master capture publications. These are the owned output
    /// nodes, not the mixer sinks or the loopbacks' capture-side inputs.
    /// Valid only for this known graph observation and desired-state revision.
    pub mix_publications: IndexMap<MixId, NodeIdentity>,
    /// Recording clients linked directly to the proven publications.
    pub recording_clients: IndexMap<MixId, Vec<RecordingClient>>,
    /// Proven owned application-channel inputs for injected audio, before DSP
    /// and per-mix sends. Never authorize a write from an unknown observation.
    pub source_inputs: IndexMap<SourceId, NodeIdentity>,
    /// Exact device captures whose muted rows have no unsilenced owned routes.
    /// Valid only for this known observation and its desired-state revision.
    pub silent_sources: HashMap<SourceId, NodeIdentity>,
    pub revision: u64,
}
impl MixerObservation {
    /// Only known observations for the active revision can prove Wave Cast
    /// routes. A separate routing error can coexist with proven endpoints.
    pub fn take_wavecast_routes(
        &mut self,
        desired: &DesiredState,
        revision: u64,
    ) -> Option<Arc<WaveCastRoutes>> {
        (self.observation.known().is_some() && self.revision == revision).then(|| {
            Arc::new(WaveCastRoutes {
                observed_at: self.observed_at,
                publications: std::mem::take(&mut self.mix_publications),
                inputs: self
                    .source_inputs
                    .iter()
                    .filter(|(id, _)| {
                        desired
                            .sources
                            .get(*id)
                            .is_some_and(Source::is_wavecast_input)
                    })
                    .map(|(id, identity)| (id.clone(), identity.clone()))
                    .collect(),
            })
        })
    }
}
impl Default for MixerObservation {
    fn default() -> Self {
        Self {
            observation: Observation::Unknown(unavailable("Graph has not been observed")),
            observed_at: Instant::now(),
            captures: Vec::new(),
            streams: Vec::new(),
            outputs: Vec::new(),
            default_sink: None,
            meter_targets: Vec::new(),
            errors: Vec::new(),
            mix_identities: IndexMap::new(),
            mix_publications: IndexMap::new(),
            recording_clients: IndexMap::new(),
            source_inputs: IndexMap::new(),
            silent_sources: HashMap::new(),
            revision: 0,
        }
    }
}
#[derive(Clone, Debug)]
pub enum MixerEvent {
    Observed(MixerObservation),
    MasterObserved {
        mix: MixId,
        revision: u64,
        identity: NodeIdentity,
        level: f64,
        muted: bool,
    },
}

/// A node collection is deliberately not keyed by node.name: stream names need not be unique.
#[derive(Clone, Debug)]
pub struct GraphNode {
    pub id: u32,
    pub identity: NodeIdentity,
    pub name: String,
    pub properties: Map<String, Value>,
    /// Current node Props mute; missing or malformed parameters are unknown.
    pub muted: Option<bool>,
}
#[derive(Clone, Debug)]
pub struct GraphPort {
    pub id: u32,
    pub node: u32,
    pub output: bool,
    pub channel: String,
}
#[derive(Clone, Debug)]
pub struct GraphSink {
    pub node: u32,
    pub pulse_index: u32,
    pub level: f64,
    pub muted: bool,
}
#[derive(Clone, Debug)]
pub struct GraphSnapshot {
    pub cookie: u32,
    pub nodes: Vec<GraphNode>,
    pub ports: Vec<GraphPort>,
    pub links: HashSet<(u32, u32)>,
    pub sinks: HashMap<String, GraphSink>,
    pub captures: Vec<CaptureSnapshot>,
    pub streams: Vec<StreamSnapshot>,
    pub outputs: Vec<OutputSnapshot>,
    pub default_sink: Option<String>,
    names: HashMap<String, Vec<usize>>,
    identities: HashMap<NodeIdentity, usize>,
}
impl GraphSnapshot {
    pub fn node(&self, name: &str) -> Option<&GraphNode> {
        let entries = self.names.get(name)?;
        if entries.len() == 1 {
            self.nodes.get(entries[0])
        } else {
            None
        }
    }
    pub fn identity(&self, id: &NodeIdentity) -> Option<&GraphNode> {
        self.identities.get(id).and_then(|i| self.nodes.get(*i))
    }
    /// A routable intake: a Pulse sink, or an application channel hidden
    /// from Pulse clients (see [`HIDDEN_SINK_CLASS`]).
    fn intake_available(&self, name: &str) -> bool {
        self.sinks.contains_key(name) || self.node(name).is_some_and(is_hidden_sink)
    }
    fn owned(&self, name: &str, owner: &str) -> Option<&GraphNode> {
        self.node(name).filter(|node| {
            node.properties
                .get("openwave.owner")
                .and_then(Value::as_str)
                == Some(owner)
        })
    }

    fn mapped_links(&self, source: u32, target: u32) -> Vec<(u32, u32)> {
        let outputs: Vec<_> = self
            .ports
            .iter()
            .filter(|p| p.node == source && p.output)
            .collect();
        if outputs.is_empty() {
            return Vec::new();
        }
        self.ports
            .iter()
            .filter(|p| p.node == target && !p.output)
            .enumerate()
            .map(|(index, dest)| {
                let origin = outputs
                    .iter()
                    .copied()
                    .find(|p| !p.channel.is_empty() && p.channel == dest.channel)
                    .unwrap_or(outputs[index % outputs.len()]);
                (origin.id, dest.id)
            })
            .collect()
    }

    fn incoming_links(&self, target: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.links.iter().copied().filter(move |edge| {
            self.ports
                .iter()
                .any(|port| port.node == target && !port.output && port.id == edge.1)
        })
    }

    fn has_exclusive_feed(&self, source: u32, target: u32) -> bool {
        let expected = self.mapped_links(source, target);
        !expected.is_empty()
            && expected.iter().all(|edge| self.links.contains(edge))
            && self
                .incoming_links(target)
                .all(|edge| expected.contains(&edge))
    }

    fn recording_clients(
        &self,
        publications: &IndexMap<MixId, NodeIdentity>,
        observed_links: &HashSet<(u32, u32)>,
    ) -> IndexMap<MixId, Vec<RecordingClient>> {
        if publications.is_empty() {
            return IndexMap::new();
        }
        let recorders: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| {
                node.properties.get("media.class").and_then(Value::as_str)
                    == Some("Stream/Input/Audio")
            })
            .filter_map(|node| {
                let inputs: Vec<_> = self
                    .ports
                    .iter()
                    .filter(|port| port.node == node.id && !port.output)
                    .map(|port| port.id)
                    .collect();
                (!inputs.is_empty()).then_some((node, inputs))
            })
            .collect();
        publications
            .iter()
            .filter_map(|(mix, publication)| {
                let source = self.identity(publication)?;
                let outputs: Vec<_> = self
                    .ports
                    .iter()
                    .filter(|port| port.node == source.id && port.output)
                    .map(|port| port.id)
                    .collect();
                if outputs.is_empty() {
                    return None;
                }

                let mut clients = Vec::new();
                for (recorder, inputs) in &recorders {
                    let mut linked_inputs = HashSet::new();
                    let mut linked_outputs = HashSet::new();
                    for &output in &outputs {
                        for &input in inputs {
                            if observed_links.contains(&(output, input)) {
                                linked_outputs.insert(output);
                                linked_inputs.insert(input);
                            }
                        }
                    }
                    // Mono clients may use one link. For stereo, do not report
                    // a partially attached pair or count the same port twice.
                    let required = outputs.len().min(inputs.len());
                    if linked_inputs.len() >= required && linked_outputs.len() >= required {
                        let name = ["application.name", "node.description"]
                            .iter()
                            .filter_map(|key| recorder.properties.get(*key).and_then(Value::as_str))
                            .map(str::trim)
                            .find(|name| !name.is_empty())
                            .unwrap_or(&recorder.name);
                        clients.push(RecordingClient {
                            identity: recorder.identity.clone(),
                            name: name.into(),
                        });
                    }
                }
                clients.sort_by(|left, right| {
                    left.name.cmp(&right.name).then_with(|| {
                        left.identity
                            .object_serial
                            .cmp(&right.identity.object_serial)
                    })
                });
                (!clients.is_empty()).then(|| (mix.clone(), clients))
            })
            .collect()
    }

    pub fn core_cookie(objects: &Value) -> Result<u32> {
        let objects = objects
            .as_array()
            .ok_or_else(|| unavailable("pw-dump did not return an array"))?;
        let mut cores = objects
            .iter()
            .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Core"));
        let cookie = required_number(
            cores
                .next()
                .and_then(|o| o.get("info"))
                .and_then(|i| i.get("cookie")),
            "Core cookie",
        )?;
        if cores.next().is_some() {
            return Err(identity_error("Multiple PipeWire Core identities"));
        }
        Ok(cookie)
    }
    /// Parse one coherent server observation. Missing/malformed state is not an empty graph.
    pub fn parse(
        objects: &Value,
        sinks: &Value,
        sources: &Value,
        inputs: &Value,
        modules: &Value,
        default_sink: Option<String>,
    ) -> Result<Self> {
        let cookie = Self::core_cookie(objects)?;
        fn array(value: &Value) -> Result<&[Value]> {
            value
                .as_array()
                .map(Vec::as_slice)
                .ok_or_else(|| unavailable("Expected Pulse graph array"))
        }
        let pulse_sinks = array(sinks)?;
        let pulse_sources = array(sources)?;
        let pulse_inputs = array(inputs)?;
        let _modules = array(modules)?;
        let mut graph = Self {
            cookie,
            nodes: Vec::new(),
            ports: Vec::new(),
            links: HashSet::new(),
            sinks: HashMap::new(),
            captures: Vec::new(),
            streams: Vec::new(),
            outputs: Vec::new(),
            default_sink,
            names: HashMap::new(),
            identities: HashMap::new(),
        };
        let mut devices = HashMap::new();
        let mut object_ids = HashSet::new();
        for object in objects.as_array().expect("validated array") {
            let id = required_number(object.get("id"), "object id")?;
            if !object_ids.insert(id) {
                return Err(identity_error("Duplicate PipeWire object id"));
            }
            let typ = required_text(object.get("type"), "object type")?;
            if !matches!(
                typ.rsplit(':').next(),
                Some("Node" | "Port" | "Link" | "Device")
            ) {
                continue;
            }
            let info = object
                .get("info")
                .and_then(Value::as_object)
                .ok_or_else(|| unavailable("Missing graph object info"))?;
            if typ.ends_with(":Link") {
                graph.links.insert((
                    required_number(info.get("output-port-id"), "output port")?,
                    required_number(info.get("input-port-id"), "input port")?,
                ));
                continue;
            }
            let props = info
                .get("props")
                .and_then(Value::as_object)
                .ok_or_else(|| unavailable("Missing graph properties"))?;
            if typ.ends_with(":Device") {
                devices.insert(id, props.clone());
            } else if typ.ends_with(":Node") {
                let name = required_text(props.get("node.name"), "node.name")?;
                let identity = NodeIdentity {
                    server_cookie: cookie,
                    object_serial: text(props.get("object.serial"))
                        .unwrap_or_else(|| id.to_string()),
                };
                if graph
                    .identities
                    .insert(identity.clone(), graph.nodes.len())
                    .is_some()
                {
                    return Err(identity_error("Duplicate node runtime identity"));
                }
                graph
                    .names
                    .entry(name.clone())
                    .or_default()
                    .push(graph.nodes.len());
                graph.nodes.push(GraphNode {
                    id,
                    identity,
                    name,
                    properties: props.clone(),
                    muted: info
                        .get("params")
                        .and_then(|params| params.get("Props"))
                        .and_then(Value::as_array)
                        .filter(|props| props.len() == 1)
                        .and_then(|props| props[0].get("mute"))
                        .and_then(Value::as_bool),
                });
            } else {
                let direction = required_text(props.get("port.direction"), "port.direction")?;
                if direction != "in" && direction != "out" {
                    return Err(unavailable("Invalid port direction"));
                }
                graph.ports.push(GraphPort {
                    id,
                    node: required_number(props.get("node.id"), "port node")?,
                    output: direction == "out",
                    channel: text(props.get("audio.channel")).unwrap_or_default(),
                });
            }
        }
        let node_ids: HashSet<_> = graph.nodes.iter().map(|n| n.id).collect();
        if graph.ports.iter().any(|p| !node_ids.contains(&p.node)) {
            return Err(unavailable("Partial graph: port has no node"));
        }
        let port_ids: HashSet<_> = graph.ports.iter().map(|p| p.id).collect();
        if graph
            .links
            .iter()
            .any(|(a, b)| !port_ids.contains(a) || !port_ids.contains(b))
        {
            return Err(unavailable("Partial graph: link has no port"));
        }
        let mut sink_indices = HashMap::new();
        for sink in pulse_sinks {
            let name = required_text(sink.get("name"), "sink name")?;
            let node = graph
                .node(&name)
                .ok_or_else(|| unavailable(format!("Partial or ambiguous sink {name}")))?
                .clone();
            check_pulse_identity(sink, &node)?;
            let index = required_number(sink.get("index"), "sink index")?;
            let volumes = sink
                .get("volume")
                .and_then(Value::as_object)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| unavailable("Missing sink volume"))?;
            let mut level = 0.0_f64;
            // Preserve the normalized Pulse/wpctl volume coordinate used by saved state.
            for entry in volumes.values() {
                level = level.max(
                    f64::from(required_number(entry.get("value"), "channel volume")?) / 65536.0,
                );
            }
            if !level.is_finite() {
                return Err(unavailable("Invalid sink volume"));
            }
            let muted = sink
                .get("mute")
                .and_then(Value::as_bool)
                .ok_or_else(|| unavailable("Missing sink mute"))?;
            if sink_indices.insert(index, name.clone()).is_some() || graph.sinks.contains_key(&name)
            {
                return Err(identity_error("Duplicate Pulse sink identity"));
            }
            graph.sinks.insert(
                name.clone(),
                GraphSink {
                    node: node.id,
                    pulse_index: index,
                    level: level.clamp(0.0, 1.0),
                    muted,
                },
            );
            if !name.starts_with("openwave_") {
                graph.outputs.push(OutputSnapshot {
                    identity: node.identity,
                    node_id: node.id,
                    node_name: name.clone(),
                    name: text(sink.get("description")).unwrap_or_else(|| name.clone()),
                    priority: text(node.properties.get("priority.session"))
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                    is_wave: wave_name(&name),
                    volume: level.clamp(0.0, 1.0),
                    muted,
                    properties: node.properties,
                });
            }
        }
        let mut pulse_by_serial = HashMap::new();
        for input in pulse_inputs {
            let serial = required_text(
                input.get("properties").and_then(|p| p.get("object.serial")),
                "sink input object.serial",
            )?;
            if pulse_by_serial.insert(serial, input).is_some() {
                return Err(identity_error("Duplicate Pulse stream serial"));
            }
        }
        let mut source_mutes = HashMap::new();
        for source in pulse_sources {
            let name = required_text(source.get("name"), "source name")?;
            let muted = source
                .get("mute")
                .and_then(Value::as_bool)
                .ok_or_else(|| unavailable("Missing capture mute"))?;
            if source_mutes.insert(name.clone(), (muted, source)).is_some() {
                return Err(identity_error("Duplicate Pulse capture name"));
            }
        }
        for node in &graph.nodes {
            let props = &node.properties;
            let class = props
                .get("media.class")
                .and_then(Value::as_str)
                .unwrap_or("");
            if node.name.starts_with("openwave_") {
                continue;
            }
            if class == "Stream/Output/Audio" {
                let pulse = pulse_by_serial.get(&node.identity.object_serial);
                let pulse_index = pulse
                    .map(|p| required_number(p.get("index"), "sink input index"))
                    .transpose()?;
                let sink = if let Some(pulse) = pulse {
                    let index = required_number(pulse.get("sink"), "stream destination")?;
                    match sink_indices.get(&index) {
                        Some(name) => Some(name.clone()),
                        // Pulse has no index for a channel hidden from its
                        // clients; the links show where the stream plays.
                        None if index == u32::MAX => hidden_peer(&graph, node.id),
                        None => {
                            return Err(unavailable("Partial graph: stream destination absent"));
                        }
                    }
                } else {
                    None
                };
                graph.streams.push(StreamSnapshot {
                    identity: node.identity.clone(),
                    node_id: node.id,
                    node_name: node.name.clone(),
                    app_name: text(props.get("application.name"))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| node.name.clone()),
                    binary: text(props.get("application.process.binary")).unwrap_or_default(),
                    sink,
                    pulse_index,
                });
            }
            if class == "Audio/Source" && !node.name.ends_with(".monitor") {
                let mut properties = number(props.get("device.id"))
                    .and_then(|id| devices.get(&id))
                    .cloned()
                    .unwrap_or_default();
                for key in [
                    "object.serial",
                    "object.id",
                    "node.name",
                    "audio.channels",
                    "audio.position",
                    "media.class",
                ] {
                    properties.remove(key);
                }
                properties.extend(props.clone());
                let channels = props
                    .get("audio.channels")
                    .map(|v| required_number(Some(v), "capture channels"))
                    .transpose()?;
                let muted = match source_mutes.get(&node.name) {
                    Some((mute, pulse)) => {
                        check_pulse_identity(pulse, node)?;
                        Observation::Known(*mute)
                    }
                    None => {
                        Observation::Unknown(unavailable("Capture mute observation unavailable"))
                    }
                };
                graph.captures.push(CaptureSnapshot {
                    identity: node.identity.clone(),
                    node_id: node.id,
                    node_name: node.name.clone(),
                    name: text(props.get("node.description")).unwrap_or_else(|| node.name.clone()),
                    muted,
                    channels,
                    properties,
                });
            }
        }
        graph.ports.sort_by_key(|p| p.id);
        graph.outputs.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.node_name.cmp(&b.node_name))
        });
        graph.captures.sort_by(|a, b| {
            a.node_name
                .cmp(&b.node_name)
                .then_with(|| a.node_id.cmp(&b.node_id))
        });
        Ok(graph)
    }
}
fn check_pulse_identity(pulse: &Value, node: &GraphNode) -> Result<()> {
    if let Some(serial) = text(pulse.get("properties").and_then(|p| p.get("object.serial"))) {
        if serial != node.identity.object_serial {
            return Err(identity_error("Pulse/PipeWire generation mismatch"));
        }
    }
    Ok(())
}

/// Injectable process boundary, also used by deterministic graph lifecycle regressions.
/// Implementations must report failures, not infer success from a live process.
pub trait RoutingChild: Send {
    fn running(&mut self) -> Result<bool>;
    fn terminate(&mut self) -> Result<()>;
}
impl RoutingChild for OwnedChild {
    fn running(&mut self) -> Result<bool> {
        Ok(self.try_wait()?.is_none())
    }
    fn terminate(&mut self) -> Result<()> {
        OwnedChild::terminate(self)
    }
}
pub trait GraphBackend: Send {
    fn snapshot(&mut self) -> Result<GraphSnapshot>;
    fn write_definitions(&mut self, mixes: &Mixes) -> Result<()>;
    fn create_sink(&mut self, name: &str, description: &str, owner: &str) -> Result<u32>;
    /// Whether this installation created a runtime sink with this owner token.
    /// A successor process adopts only such sinks after a crash or kill.
    fn created_owner(&self, _owner: &str) -> bool {
        false
    }
    fn unload_module(&mut self, module: u32) -> Result<()>;
    fn destroy_node(&mut self, node: u32) -> Result<()>;
    fn move_stream(&mut self, stream: &StreamSnapshot, sink: &str) -> Result<()>;
    /// Whether application channels are created hidden from Pulse clients,
    /// so other programs cannot pick them as an output device.
    fn hides_channels(&self) -> bool {
        false
    }
    /// Create an application channel that only OpenWave can route to.
    fn create_hidden_sink(&mut self, name: &str, description: &str, owner: &str) -> Result<u32> {
        self.create_sink(name, description, owner)
    }
    /// Send a stream to a hidden channel through the session manager.
    fn target_stream(&mut self, stream: &StreamSnapshot, sink: &str) -> Result<()> {
        self.move_stream(stream, sink)
    }
    fn link(&mut self, source: u32, target: u32) -> Result<()>;
    fn set_level(&mut self, node: u32, level: f64, muted: bool) -> Result<()>;
    /// Volume alone, for a node whose mute already matches the request.
    fn set_volume(&mut self, node: u32, level: f64) -> Result<()>;
    fn set_capture_mute(&mut self, node: &CaptureSnapshot, muted: bool) -> Result<()>;
    fn spawn_loopback(
        &mut self,
        name: &str,
        owner: &str,
        description: Option<&str>,
    ) -> Result<Box<dyn RoutingChild>>;
    fn spawn_filter(&mut self, config: &Path) -> Result<Box<dyn RoutingChild>>;
    fn spawn_plugins(
        &mut self,
        _config: &Path,
        _name: &str,
        _owner: &str,
        _description: &str,
    ) -> Result<Box<dyn RoutingChild>> {
        Err(unavailable(
            "Plugin worker is unavailable in this graph backend",
        ))
    }
    fn spawn_plugins_with_control(
        &mut self,
        config: &Path,
        name: &str,
        owner: &str,
        description: &str,
    ) -> Result<(Box<dyn RoutingChild>, Option<UnixStream>)> {
        self.spawn_plugins(config, name, owner, description)
            .map(|child| (child, None))
    }
}

#[derive(serde::Deserialize)]
struct PulseGraphLists {
    sinks: Vec<Value>,
    sources: Vec<Value>,
    sink_inputs: Vec<Value>,
    modules: Vec<Value>,
}

impl PulseGraphLists {
    fn parse(output: &[u8]) -> Result<Self> {
        // The bulk response has named lists. Serde structs also accept positional arrays.
        if output.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(unavailable("pactl list: expected a JSON object"));
        }
        serde_json::from_slice(output).map_err(|error| unavailable(format!("pactl list: {error}")))
    }
}

#[cfg(test)]
mod pulse_graph_list_tests {
    use super::*;

    #[test]
    fn bulk_response_accepts_named_lists_and_ignores_additional_lists() {
        let lists = PulseGraphLists::parse(
            br#"{"sinks":[{"index":1}],"sources":[],"sink_inputs":[{"index":2}],"modules":[],"cards":[{"index":3}]}"#,
        )
        .unwrap();
        assert_eq!(lists.sinks, [json!({"index": 1})]);
        assert!(lists.sources.is_empty());
        assert_eq!(lists.sink_inputs, [json!({"index": 2})]);
        assert!(lists.modules.is_empty());
    }

    #[test]
    fn bulk_response_requires_each_named_array() {
        let complete = json!({"sinks": [], "sources": [], "sink_inputs": [], "modules": []});
        assert!(PulseGraphLists::parse(&serde_json::to_vec(&complete).unwrap()).is_ok());
        for field in ["sinks", "sources", "sink_inputs", "modules"] {
            let mut partial = complete.clone();
            partial.as_object_mut().unwrap().remove(field);
            assert!(PulseGraphLists::parse(&serde_json::to_vec(&partial).unwrap()).is_err());
            partial[field] = Value::Null;
            assert!(PulseGraphLists::parse(&serde_json::to_vec(&partial).unwrap()).is_err());
        }
        assert!(PulseGraphLists::parse(b"[[],[],[],[]]").is_err());
        assert!(
            PulseGraphLists::parse(
                br#"{"sinks":[],"sources":[],"sink_inputs":[],"modules":[],"sinks":[]}"#,
            )
            .is_err()
        );
    }
}

pub struct SubprocessPipeWire {
    paths: RuntimePaths,
    runner: CommandRunner,
}
impl SubprocessPipeWire {
    pub fn new(paths: RuntimePaths, cancel: Arc<AtomicBool>) -> Self {
        Self {
            paths,
            runner: CommandRunner::new(cancel),
        }
    }
    fn run(&self, program: &str, args: &[String]) -> Result<Vec<u8>> {
        Ok(self.runner.run(program, args, COMMAND_TIMEOUT)?.stdout)
    }
    fn json(&self, program: &str, args: &[String]) -> Result<Value> {
        serde_json::from_slice(&self.run(program, args)?)
            .map_err(|e| unavailable(format!("{program}: {e}")))
    }
    fn command(&self, program: &str, args: &[String]) -> Result<()> {
        self.run(program, args).map(|_| ())
    }
}
impl GraphBackend for SubprocessPipeWire {
    fn snapshot(&mut self) -> Result<GraphSnapshot> {
        let objects = self.json("pw-dump", &[])?;
        let cookie = GraphSnapshot::core_cookie(&objects)?;
        let pulse =
            PulseGraphLists::parse(&self.run("pactl", &["--format=json".into(), "list".into()])?)?;
        let default = if !pulse.sinks.is_empty() {
            let raw = self.run("pactl", &["get-default-sink".into()])?;
            Some(
                String::from_utf8(raw)
                    .map_err(|_| unavailable("Invalid default sink text"))?
                    .trim()
                    .to_owned(),
            )
        } else {
            None
        };
        let after = self.json("pw-dump", &[])?;
        if GraphSnapshot::core_cookie(&after)? != cookie {
            return Err(identity_error("PipeWire server restarted during discovery"));
        }
        let graph = GraphSnapshot::parse(
            &objects,
            &Value::Array(pulse.sinks),
            &Value::Array(pulse.sources),
            &Value::Array(pulse.sink_inputs),
            &Value::Array(pulse.modules),
            default,
        )?;
        // A cookie alone cannot detect a node recycled between the independent clients.
        let later_nodes: HashMap<_, _> = after
            .as_array()
            .expect("validated array")
            .iter()
            .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node"))
            .map(|o| {
                (
                    number(o.get("id")),
                    text(
                        o.get("info")
                            .and_then(|i| i.get("props"))
                            .and_then(|p| p.get("object.serial")),
                    ),
                )
            })
            .collect();
        for node in &graph.nodes {
            let expected = text(node.properties.get("object.serial"));
            if later_nodes.get(&Some(node.id)) != Some(&expected) {
                return Err(identity_error("PipeWire nodes changed during discovery"));
            }
        }
        Ok(graph)
    }
    fn write_definitions(&mut self, mixes: &Mixes) -> Result<()> {
        crate::setup::write_mixes_conf(&self.paths, mixes)
    }
    fn created_owner(&self, owner: &str) -> bool {
        owner_ledger()
            .and_then(|path| Ok(std::fs::read_to_string(path)?))
            .is_ok_and(|ledger| ledger.lines().any(|line| line == owner))
    }
    fn create_sink(&mut self, name: &str, description: &str, owner: &str) -> Result<u32> {
        self.load_null_sink(name, description, owner, false)
    }
    fn hides_channels(&self) -> bool {
        true
    }
    fn create_hidden_sink(&mut self, name: &str, description: &str, owner: &str) -> Result<u32> {
        self.load_null_sink(name, description, owner, true)
    }
    fn target_stream(&mut self, stream: &StreamSnapshot, sink: &str) -> Result<()> {
        // pipewire-pulse cannot move a stream to a node it does not list;
        // WirePlumber follows the stream's target.object metadata instead.
        self.command(
            "pw-metadata",
            &[
                stream.node_id.to_string(),
                "target.object".into(),
                sink.into(),
            ],
        )
    }
    fn unload_module(&mut self, module: u32) -> Result<()> {
        self.command("pactl", &["unload-module".into(), module.to_string()])
    }
    fn destroy_node(&mut self, node: u32) -> Result<()> {
        self.command("pw-cli", &["destroy".into(), node.to_string()])
    }
    fn move_stream(&mut self, stream: &StreamSnapshot, sink: &str) -> Result<()> {
        let index = stream
            .pulse_index
            .ok_or_else(|| unavailable(format!("No move capability for {}", stream.node_name)))?;
        self.command(
            "pactl",
            &["move-sink-input".into(), index.to_string(), sink.into()],
        )
    }
    fn link(&mut self, source: u32, target: u32) -> Result<()> {
        self.command("pw-link", &[source.to_string(), target.to_string()])
    }
    fn set_level(&mut self, node: u32, level: f64, muted: bool) -> Result<()> {
        // Set attenuation before unmuting. On a mute request mute first, even if volume then fails.
        if muted {
            self.command("wpctl", &["set-mute".into(), node.to_string(), "1".into()])?;
        }
        // Saved source/send/master levels already use wpctl's normalized volume scale.
        self.command(
            "wpctl",
            &["set-volume".into(), node.to_string(), level.to_string()],
        )?;
        if !muted {
            self.command("wpctl", &["set-mute".into(), node.to_string(), "0".into()])?;
        }
        Ok(())
    }
    fn set_volume(&mut self, node: u32, level: f64) -> Result<()> {
        self.command(
            "wpctl",
            &["set-volume".into(), node.to_string(), level.to_string()],
        )
    }
    fn set_capture_mute(&mut self, node: &CaptureSnapshot, muted: bool) -> Result<()> {
        self.command(
            "wpctl",
            &[
                "set-mute".into(),
                node.node_id.to_string(),
                if muted { "1" } else { "0" }.into(),
            ],
        )
    }
    fn spawn_loopback(
        &mut self,
        name: &str,
        owner: &str,
        description: Option<&str>,
    ) -> Result<Box<dyn RoutingChild>> {
        let capture_name = format!("{name}_cap");
        let capture = json!({"node.name":capture_name,"media.name":capture_name,"node.autoconnect":false,"audio.channels":2,"audio.position":["FL","FR"],"openwave.owner":owner});
        let mut playback = json!({"node.name":name,"media.name":name,"node.autoconnect":false,"audio.channels":2,"audio.position":["FL","FR"],"openwave.owner":owner});
        if let Some(description) = description {
            playback.as_object_mut().expect("object").extend(json!({"media.class":"Audio/Source","node.virtual":true,"node.description":description}).as_object().expect("object").clone());
        }
        let args = [
            format!(
                "--capture-props={}",
                routing::properties(capture.as_object().expect("object"))?
            ),
            format!(
                "--playback-props={}",
                routing::properties(playback.as_object().expect("object"))?
            ),
        ];
        Ok(Box::new(OwnedChild::spawn_in(
            &self.paths,
            "pw-loopback",
            &args,
            Stdio::null(),
        )?))
    }
    fn spawn_filter(&mut self, config: &Path) -> Result<Box<dyn RoutingChild>> {
        let config = config
            .to_str()
            .ok_or_else(|| OperationError::invalid("Non-UTF8 filter config path"))?;
        Ok(Box::new(OwnedChild::spawn_in(
            &self.paths,
            "pipewire",
            &["-c".into(), config.into()],
            Stdio::null(),
        )?))
    }
    fn spawn_plugins_with_control(
        &mut self,
        config: &Path,
        name: &str,
        owner: &str,
        description: &str,
    ) -> Result<(Box<dyn RoutingChild>, Option<UnixStream>)> {
        let worker = self.paths.bin_file("openwave-plugin-live")?;
        let worker = worker
            .to_str()
            .ok_or_else(|| OperationError::invalid("Non-UTF8 plugin worker path"))?;
        let config = config
            .to_str()
            .ok_or_else(|| OperationError::invalid("Non-UTF8 plugin request path"))?;
        let (supervisor, child_socket) = UnixStream::pair()?;
        let child = OwnedChild::spawn_with_socket_in(
            &self.paths,
            worker,
            &[
                "--request".into(),
                config.into(),
                "--node".into(),
                name.into(),
                "--owner".into(),
                owner.into(),
                "--description".into(),
                description.into(),
                "--control-stdin".into(),
            ],
            child_socket,
        )?;
        Ok((Box::new(child), Some(supervisor)))
    }
}
impl SubprocessPipeWire {
    fn load_null_sink(
        &mut self,
        name: &str,
        description: &str,
        owner: &str,
        hidden: bool,
    ) -> Result<u32> {
        // Record the token before the sink exists, so a crash right after
        // creation still leaves the successor proof of ownership.
        remember_owner(owner)?;
        let mut props = json!({"node.description":description,"media.name":name,"openwave.owner":owner,"priority.session":0,"monitor.channel-volumes":true,"state.restore-props":false});
        if hidden {
            // pipewire-pulse lists only Audio/Sink nodes, so this channel is
            // invisible to other programs while its ports stay routable.
            props["media.class"] = json!(HIDDEN_SINK_CLASS);
        }
        let props = routing::pulse_properties(props.as_object().expect("object"))?;
        let output = self.run(
            "pactl",
            &[
                "load-module".into(),
                "module-null-sink".into(),
                format!("sink_name={name}"),
                "channels=2".into(),
                "channel_map=front-left,front-right".into(),
                format!("sink_properties={props}"),
            ],
        )?;
        std::str::from_utf8(&output)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| unavailable("Invalid Pulse module handle"))
    }
}

#[derive(Clone)]
struct CaptureMuteRequest {
    binding: CaptureBinding,
    muted: bool,
    written: Option<NodeIdentity>,
}
#[derive(Default)]
struct Control {
    revision: u64,
    desired: Option<Arc<DesiredState>>,
    bindings: IndexMap<String, CaptureBinding>,
    capture_requests: IndexMap<String, CaptureMuteRequest>,
    plugin_endpoints: HashMap<SourceId, plugins::ReadyEditor>,
    wake: bool,
    stopped: bool,
}
struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
}
pub struct Mixer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<(Reconciler, thread::Result<Result<()>>)>>,
    cleanup: Option<Reconciler>,
    failure: Option<OperationError>,
}
impl Mixer {
    pub fn start(
        paths: RuntimePaths,
        readiness: CaptureReadiness,
    ) -> Result<(Self, mpsc::Receiver<MixerEvent>)> {
        // Commands finish within their own deadline; shutdown then uses the same boundary
        // to restore streams. Cancelling that boundary would cancel owed restoration.
        Self::start_with_backend(
            Box::new(SubprocessPipeWire::new(
                paths,
                Arc::new(AtomicBool::new(false)),
            )),
            readiness,
            POLL_INTERVAL,
        )
    }
    pub fn start_with_backend(
        backend: Box<dyn GraphBackend>,
        readiness: CaptureReadiness,
        interval: Duration,
    ) -> Result<(Self, mpsc::Receiver<MixerEvent>)> {
        if interval.is_zero() {
            return Err(OperationError::invalid("Mixer interval must be positive"));
        }
        let shared = Arc::new(Shared {
            control: Mutex::new(Control::default()),
            wake: Condvar::new(),
        });
        let worker_shared = shared.clone();
        let (sender, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("openwave-mixer".into())
            .spawn(move || {
                let mut worker = Reconciler::new(backend, readiness, worker_shared, sender);
                let result = catch_unwind(AssertUnwindSafe(|| worker.run(interval)));
                if let Some(trace) = worker.graph_trace.take() {
                    trace.emit();
                }
                (worker, result)
            })?;
        Ok((
            Self {
                shared,
                thread: Some(thread),
                cleanup: None,
                failure: None,
            },
            receiver,
        ))
    }
    pub fn set_desired(
        &self,
        revision: u64,
        desired: Arc<DesiredState>,
        bindings: IndexMap<String, CaptureBinding>,
    ) -> Result<()> {
        let mut control = self
            .shared
            .control
            .lock()
            .map_err(|_| unavailable("Mixer control lock poisoned"))?;
        if control.stopped {
            return Err(OperationError::new(ErrorCode::Frozen, "Mixer stopped"));
        }
        if control.desired.is_some() && revision < control.revision {
            return Err(OperationError::invalid("Stale mixer revision"));
        }
        for (name, binding) in &bindings {
            let owners: HashSet<_> = desired
                .sources
                .iter()
                .filter(|(_, s)| s.kind == SourceKind::Device && s.node_name == *name)
                .map(|(id, _)| id)
                .collect();
            if owners.is_empty()
                || owners.len() != binding.owners.len()
                || !owners.iter().all(|id| binding.owners.contains(id))
            {
                return Err(identity_error(
                    "Capture binding does not match exact source owners",
                ));
            }
        }
        control.capture_requests.retain(|name, request| {
            bindings
                .get(name)
                .is_some_and(|current| same_binding(current, &request.binding))
        });
        control.revision = revision;
        control.desired = Some(desired);
        control.bindings = bindings;
        control.wake = true;
        self.shared.wake.notify_one();
        Ok(())
    }
    pub fn set_capture_mute(
        &self,
        node_name: String,
        binding: CaptureBinding,
        muted: bool,
    ) -> Result<()> {
        let mut control = self
            .shared
            .control
            .lock()
            .map_err(|_| unavailable("Mixer control lock poisoned"))?;
        if control.stopped {
            return Err(OperationError::new(ErrorCode::Frozen, "Mixer stopped"));
        }
        if !control
            .bindings
            .get(&node_name)
            .is_some_and(|current| same_binding(current, &binding))
        {
            return Err(identity_error("Capture binding expired"));
        }
        control.capture_requests.insert(
            node_name,
            CaptureMuteRequest {
                binding,
                muted,
                written: None,
            },
        );
        control.wake = true;
        self.shared.wake.notify_one();
        Ok(())
    }
    /// Obtain the ready, exact live generation without making a worker call.
    pub fn live_plugin_session(
        &self,
        source: &SourceId,
        expected: &[PluginEntry],
    ) -> Result<LivePluginSession> {
        let control = self
            .shared
            .control
            .lock()
            .map_err(|_| unavailable("Mixer control lock poisoned"))?;
        if control.stopped {
            return Err(OperationError::new(ErrorCode::Frozen, "Mixer stopped"));
        }
        let desired = control
            .desired
            .as_ref()
            .and_then(|desired| desired.sources.get(source))
            .ok_or_else(|| unavailable("Unknown live plugin input"))?;
        if !plugins::same_chain(&desired.plugins, expected) {
            return Err(identity_error(
                "Plugin chain changed before the editor opened",
            ));
        }
        control
            .plugin_endpoints
            .get(source)
            .ok_or_else(|| unavailable("Live plugin chain is not ready"))?
            .session(expected)
    }
    /// Drain the worker once, retaining its exact graph ownership until cleanup succeeds.
    /// Retries run on this caller; callers must keep shutdown off the UI thread.
    /// A worker panic remains an error even if a later attempt cleans its remnants.
    pub fn stop(&mut self) -> Result<()> {
        {
            let mut control = self.shared.control.lock().unwrap_or_else(|poisoned| {
                self.failure
                    .get_or_insert_with(|| unavailable("Mixer control lock poisoned"));
                poisoned.into_inner()
            });
            control.stopped = true;
            control.capture_requests.clear();
            for (_, endpoint) in control.plugin_endpoints.drain() {
                endpoint.retire();
            }
            self.shared.wake.notify_one();
        }
        let outcome = if let Some(thread) = self.thread.take() {
            match thread.join() {
                Ok((worker, result)) => {
                    self.cleanup = Some(worker);
                    result
                }
                Err(error) => Err(error),
            }
        } else if let Some(worker) = self.cleanup.as_mut() {
            catch_unwind(AssertUnwindSafe(|| worker.teardown()))
        } else {
            Ok(Ok(()))
        };
        let result = match outcome {
            Ok(result) => result,
            Err(_) => {
                let error =
                    unavailable("Mixer worker panicked; cleanup completion cannot be guaranteed");
                self.failure.get_or_insert_with(|| error.clone());
                Err(error)
            }
        };
        if result.is_ok() {
            self.cleanup = None;
        }
        match (&self.failure, result) {
            (Some(failure), Err(error)) => Err(unavailable(format!("{failure}; {error}"))),
            (Some(failure), Ok(())) => Err(failure.clone()),
            (None, result) => result,
        }
    }
}
// Drop makes one final bounded attempt and reports failure. Only explicit stop
// retains a retryable owner; dropping it cannot authorize broader graph cleanup.
impl Drop for Mixer {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            log::warn!("Mixer shutdown: {error}");
        }
    }
}

#[derive(Clone)]
struct OwnedSink {
    cookie: u32,
    module: u32,
    owner: String,
    missing: u8,
}
#[derive(Clone)]
struct PersistentSink {
    identity: NodeIdentity,
    definition: Mix,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RouteKey {
    Cell(SourceId, MixId),
    Capture(MixId),
    Output(MixId, usize),
}
#[derive(Clone, Debug, PartialEq)]
struct RouteSpec {
    source: NodeIdentity,
    target: Option<NodeIdentity>,
    description: Option<String>,
}
struct Route {
    child: Box<dyn RoutingChild>,
    spec: RouteSpec,
    name: String,
    owner: String,
    applied: Option<(NodeIdentity, f64, bool)>,
    // Global id of the playback node in the last snapshot that saw it. Valid only
    // while the child runs: retune trusts it without a snapshot of its own.
    node: Option<u32>,
    missing: u8,
}
#[derive(Clone, Debug, PartialEq)]
struct EffectSpec {
    raw: NodeIdentity,
    channels: u32,
    source: Source,
}
struct Effect {
    child: Box<dyn RoutingChild>,
    _file: tempfile::NamedTempFile,
    spec: EffectSpec,
    owner: String,
    name: String,
    started: Instant,
}
#[derive(Clone)]
struct Master {
    identity: NodeIdentity,
    requested: (f64, bool),
    confirmed: bool,
    // Last successfully restored generation remains connected on successful edits.
    restored: bool,
    emitted: Option<(f64, bool)>,
    emitted_revision: Option<u64>,
}
struct Reconciled {
    silence_blocked: HashSet<SourceId>,
    mix_publications: IndexMap<MixId, NodeIdentity>,
}
enum GraphCycle {
    Verified(Instant),
    SnapshotIdentityError,
    Unverified,
}
#[derive(Clone)]
struct MovedStream {
    original: Option<String>,
    intake: String,
    absent_once: bool,
}
struct Reconciler {
    backend: Box<dyn GraphBackend>,
    readiness: CaptureReadiness,
    shared: Arc<Shared>,
    events: mpsc::Sender<MixerEvent>,
    desired: Arc<DesiredState>,
    revision: Option<u64>,
    matcher: NormalizedMatcher,
    normalized: HashMap<NodeIdentity, (StreamSnapshot, NormalizedStream)>,
    cookie: Option<u32>,
    definitions: Option<Mixes>,
    last: MixerObservation,
    discovery_error: Option<OperationError>,
    sinks: HashMap<String, OwnedSink>,
    persistent: HashMap<String, PersistentSink>,
    removed: HashMap<String, PersistentSink>,
    routes: HashMap<RouteKey, Route>,
    effects: HashMap<SourceId, Effect>,
    plugins: HashMap<SourceId, plugins::RunningChain>,
    microphone_fx: HashMap<SourceId, plugins::MicrophoneFx>,
    microphone_followup: bool,
    plugin_retry: HashMap<SourceId, (plugins::Spec, Instant)>,
    effect_retry: HashMap<SourceId, (EffectSpec, Instant)>,
    masters: HashMap<MixId, Master>,
    moved: HashMap<NodeIdentity, MovedStream>,
    pending_masters: Vec<(MixId, NodeIdentity, f64, bool)>,
    graph_trace: Option<GraphTrace>,
    logged_errors: Vec<OperationIssue>,
}
impl Reconciler {
    fn new(
        backend: Box<dyn GraphBackend>,
        readiness: CaptureReadiness,
        shared: Arc<Shared>,
        events: mpsc::Sender<MixerEvent>,
    ) -> Self {
        Self {
            backend,
            readiness,
            shared,
            events,
            desired: Arc::new(DesiredState::default()),
            revision: None,
            matcher: NormalizedMatcher::new(&Sources::new()),
            normalized: HashMap::new(),
            cookie: None,
            definitions: None,
            last: MixerObservation::default(),
            sinks: HashMap::new(),
            persistent: HashMap::new(),
            discovery_error: None,
            removed: HashMap::new(),
            routes: HashMap::new(),
            effects: HashMap::new(),
            plugins: HashMap::new(),
            microphone_fx: HashMap::new(),
            microphone_followup: false,
            plugin_retry: HashMap::new(),
            effect_retry: HashMap::new(),
            masters: HashMap::new(),
            moved: HashMap::new(),
            pending_masters: Vec::new(),
            graph_trace: GraphTrace::from_env(),
            logged_errors: Vec::new(),
        }
    }
    fn run(&mut self, interval: Duration) -> Result<()> {
        // A full pass owed after in-place retunes: (first retune, quiet deadline).
        // Capped at one interval so a dial held forever still gets verified.
        let mut owed: Option<(Instant, Instant)> = None;
        let mut retrying_identity = false;
        loop {
            let (woken, captures_pending, update) = {
                let mut control = self
                    .shared
                    .control
                    .lock()
                    .map_err(|_| unavailable("Mixer control lock poisoned"))?;
                if control.stopped {
                    break;
                }
                let woken = std::mem::take(&mut control.wake);
                let pending = control
                    .capture_requests
                    .values()
                    .any(|request| request.written.is_none());
                let update = control
                    .desired
                    .as_ref()
                    .map(|desired| (control.revision, desired.clone()));
                (woken, pending, update)
            };
            let now = Instant::now();
            let mut poll = interval;
            if let Some((revision, desired)) = update {
                let first = owed.map_or(now, |(first, _)| first);
                // A capture mute rides only on the full pass; never defer it.
                let retuned = woken
                    && !captures_pending
                    && now.duration_since(first) < interval
                    && self.retune(&desired);
                self.update(revision, desired);
                if retuned {
                    owed = Some((first, now + RETUNE_SETTLE.min(interval)));
                } else if woken
                    || owed.is_none_or(|(first, quiet)| now >= quiet.min(first + interval))
                {
                    match self.cycle() {
                        GraphCycle::SnapshotIdentityError if !retrying_identity => {
                            // Unknown has already revoked route witnesses. Verify once
                            // sooner, then return to ordinary polling if churn persists.
                            retrying_identity = true;
                            poll = interval.min(MIN_GRAPH_POLL_IDLE);
                        }
                        GraphCycle::Verified(sampled_at) => {
                            retrying_identity = false;
                            // The verified observation ages from the start of sampling.
                            poll = graph_poll_delay(interval, sampled_at.elapsed());
                        }
                        GraphCycle::SnapshotIdentityError | GraphCycle::Unverified => {
                            retrying_identity = false;
                        }
                    }
                    owed = None;
                }
            }
            let control = self
                .shared
                .control
                .lock()
                .map_err(|_| unavailable("Mixer control lock poisoned"))?;
            if control.stopped {
                break;
            }
            if !control.wake {
                if self.microphone_followup {
                    poll = interval.min(MICROPHONE_CHECK_DELAY);
                }
                let timeout = owed.map_or(poll, |(first, quiet)| {
                    quiet
                        .min(first + interval)
                        .saturating_duration_since(Instant::now())
                        .min(poll)
                });
                let _guard = self
                    .shared
                    .wake
                    .wait_timeout(control, timeout)
                    .map_err(|_| unavailable("Mixer control lock poisoned"))?;
            }
        }
        self.teardown()
    }
    /// Apply an edit that only moves levels straight to the routes it touches,
    /// one volume write each, skipping the snapshot. Anything else — a mute, a
    /// level crossing zero (which opens or silences a route), a route not yet
    /// applied or not running — returns false and takes the full pass.
    fn retune(&mut self, desired: &DesiredState) -> bool {
        let old = &self.desired;
        if old.mixes != desired.mixes
            || old.scenes != desired.scenes
            || old.matrix.outputs != desired.matrix.outputs
            || old.matrix.volumes != desired.matrix.volumes
            || old.matrix.extra != desired.matrix.extra
            || !old.sources.keys().eq(desired.sources.keys())
            || !old.matrix.cells.keys().eq(desired.matrix.cells.keys())
        {
            return false;
        }
        let mut touched = HashSet::new();
        for (id, source) in &desired.sources {
            let before = &old.sources[id];
            if before.level == source.level {
                if before != source {
                    return false;
                }
                continue;
            }
            let mut probe = before.clone();
            probe.level = source.level;
            if probe != *source || (before.level <= 0.0) != (source.level <= 0.0) {
                return false;
            }
            for mid in desired.mixes.keys() {
                touched.insert((id.clone(), mid.clone()));
            }
        }
        for (key, cell) in &desired.matrix.cells {
            let before = &old.matrix.cells[key];
            if before.volume == cell.volume {
                if before != cell {
                    return false;
                }
                continue;
            }
            if before.muted != cell.muted
                || before.extra != cell.extra
                || (before.volume <= 0.0) != (cell.volume <= 0.0)
            {
                return false;
            }
            let Some((id, mid)) = desired.sources.keys().find_map(|id| {
                let mid = key.strip_prefix(id.as_str())?.strip_prefix('.')?;
                desired
                    .mixes
                    .keys()
                    .find(|m| m.as_str() == mid)
                    .map(|m| (id, m))
            }) else {
                return false;
            };
            touched.insert((id.clone(), mid.clone()));
        }
        let mut writes = Vec::new();
        for (id, mid) in touched {
            let source = &desired.sources[&id];
            let cell = desired.matrix.cell(&id, &mid);
            if cell.volume <= 0.0 {
                continue; // No route before or after; levels never cross zero here.
            }
            let level = cell.volume * source.level;
            let muted = source.muted || cell.muted || source.level <= 0.0 || cell.volume <= 0.0;
            let key = RouteKey::Cell(id, mid);
            let Some(route) = self.routes.get_mut(&key) else {
                return false;
            };
            let (Some((identity, applied, was_muted)), Some(node), Ok(true)) =
                (route.applied.clone(), route.node, route.child.running())
            else {
                return false;
            };
            if was_muted != muted {
                return false;
            }
            if applied != level {
                writes.push((key, node, identity, level, muted));
            }
        }
        if writes.is_empty() {
            return false;
        }
        for (key, node, identity, level, muted) in writes {
            let route = self.routes.get_mut(&key).expect("checked route");
            if self.backend.set_volume(node, level).is_err() {
                // The id may be stale; only a snapshot may name it again.
                route.node = None;
                return false;
            }
            route.applied = Some((identity, level, muted));
        }
        true
    }
    fn update(&mut self, revision: u64, desired: Arc<DesiredState>) {
        if self.revision == Some(revision) && Arc::ptr_eq(&self.desired, &desired) {
            return;
        }
        for (name, evidence) in &self.persistent {
            if !desired.mixes.values().any(|mix| mix.sink == *name) {
                self.removed.insert(name.clone(), evidence.clone());
            }
        }
        self.matcher = NormalizedMatcher::new(&desired.sources);
        self.desired = desired;
        self.revision = Some(revision);
    }
    fn cycle(&mut self) -> GraphCycle {
        self.microphone_followup = false;
        let observed_at = Instant::now();
        self.pending_masters.clear();
        self.discovery_error = None;
        let result = self.backend.snapshot();
        let mut timing = self
            .graph_trace
            .as_ref()
            .map(|_| CycleTiming::snapshot_finished(observed_at));
        let mut graph = match result {
            Ok(graph) => graph,
            Err(error) => {
                let retry = error.code == ErrorCode::Identity;
                let mut observation = self.last.clone();
                observation.observation = Observation::Unknown(error.clone());
                observation.mix_publications.clear();
                observation.recording_clients.clear();
                observation.source_inputs.clear();
                observation.silent_sources.clear();
                for capture in &mut observation.captures {
                    capture.muted = Observation::Unknown(error.clone());
                }
                observation.errors = vec![issue("graph", error)];
                let prepared = timing.map(|timing| timing.prepared(&observation));
                let enqueued = self.events.send(MixerEvent::Observed(observation)).is_ok();
                if let Some((trace, cycle)) = self.graph_trace.as_mut().zip(prepared) {
                    trace.record(
                        cycle,
                        GraphOutcome::Unknown,
                        Some(GraphFailure::Snapshot),
                        enqueued,
                    );
                }
                // Unknown means no mutation, including cleanup.
                return if retry {
                    GraphCycle::SnapshotIdentityError
                } else {
                    GraphCycle::Unverified
                };
            }
        };
        // Reconciliation can add optimistic links to this graph. Client
        // witnesses must come exclusively from the native sample.
        let observed_links = graph.links.clone();
        let mut errors = Vec::new();
        let (reconciled, failure) = if let Err(error) = self.observe_cookie(graph.cookie) {
            errors.push(issue("graph", error));
            (None, Some(GraphFailure::ServerIdentity))
        } else {
            match self.reconcile(&mut graph, &mut errors) {
                Ok(reconciled) => (Some(reconciled), None),
                Err(error) => {
                    errors.push(issue("routing", error));
                    (None, Some(GraphFailure::Routing))
                }
            }
        };
        if let Some(timing) = &mut timing {
            timing.reconciled();
        }
        // Log routing problems once per change so a silent graph has a cause on record.
        if errors != self.logged_errors {
            for error in errors.iter().filter(|e| !self.logged_errors.contains(e)) {
                log::warn!("Routing issue on {}: {}", error.target, error.message);
            }
            self.logged_errors = errors.clone();
        }
        if let Some(error) = self.discovery_error.take() {
            let mut observation = self.last.clone();
            observation.observation = Observation::Unknown(error.clone());
            observation.mix_publications.clear();
            observation.recording_clients.clear();
            observation.source_inputs.clear();
            observation.silent_sources.clear();
            for capture in &mut observation.captures {
                capture.muted = Observation::Unknown(error.clone());
            }
            observation.errors = errors;
            let prepared = timing.map(|timing| timing.prepared(&observation));
            let enqueued = self.events.send(MixerEvent::Observed(observation)).is_ok();
            if let Some((trace, cycle)) = self.graph_trace.as_mut().zip(prepared) {
                trace.record(
                    cycle,
                    GraphOutcome::Unknown,
                    Some(GraphFailure::Rediscovery),
                    enqueued,
                );
            }
            return GraphCycle::Unverified;
        }
        let meter_targets = self.meter_targets(&graph, &mut errors);
        let mix_identities = self
            .desired
            .mixes
            .iter()
            .filter_map(|(id, mix)| {
                self.mix_node(&graph, mix)
                    .map(|node| (id.clone(), node.identity.clone()))
            })
            .collect();
        let mut source_inputs = if reconciled.is_some() {
            self.desired
                .sources
                .iter()
                .filter_map(|(id, source)| {
                    if source.kind != SourceKind::App {
                        return None;
                    }
                    let name = routing::source_sink_name(id);
                    let handle = self.sinks.get(&name)?;
                    let node = graph.owned(&name, &handle.owner)?;
                    (handle.cookie == graph.cookie
                        && number(node.properties.get("pulse.module.id")) == Some(handle.module)
                        && graph.intake_available(&name))
                    .then(|| (id.clone(), node.identity.clone()))
                })
                .collect()
        } else {
            IndexMap::new()
        };
        let (silent_sources, mut mix_publications) = reconciled.map_or_else(
            || (HashMap::new(), IndexMap::new()),
            |result| {
                (
                    self.silent_sources(&graph, &result.silence_blocked),
                    result.mix_publications,
                )
            },
        );
        let mut recording_clients = graph.recording_clients(&mix_publications, &observed_links);
        // Reconciliation can block while a newer intent arrives. Mask those samples too,
        // not just captures written by this cycle.
        let control = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let obsolete = control.stopped
            || self.revision != Some(control.revision)
            || !control
                .desired
                .as_ref()
                .is_some_and(|desired| Arc::ptr_eq(desired, &self.desired));
        if obsolete {
            mix_publications.clear();
            recording_clients.clear();
            source_inputs.clear();
        }
        for capture in &mut graph.captures {
            if control.capture_requests.contains_key(&capture.node_name) {
                capture.muted = Observation::Unknown(unavailable(
                    "Capture mute is awaiting a matching observation",
                ));
            }
        }
        self.last = MixerObservation {
            observation: Observation::Known(()),
            observed_at,
            captures: graph.captures.clone(),
            streams: graph.streams.clone(),
            outputs: graph.outputs.clone(),
            default_sink: graph.default_sink.clone(),
            meter_targets,
            mix_identities,
            mix_publications,
            recording_clients,
            source_inputs,
            silent_sources,
            errors,
            revision: self.revision.unwrap_or(0),
        };
        let observation = self.last.clone();
        let prepared = timing.map(|timing| timing.prepared(&observation));
        let enqueued = self.events.send(MixerEvent::Observed(observation)).is_ok();
        if let Some((trace, cycle)) = self.graph_trace.as_mut().zip(prepared) {
            let outcome = if obsolete {
                GraphOutcome::Obsolete
            } else {
                GraphOutcome::Known
            };
            trace.record(cycle, outcome, failure, enqueued);
        }
        drop(control);
        for (mix, identity, level, muted) in self.pending_masters.drain(..) {
            let Ok(control) = self.shared.control.lock() else {
                continue;
            };
            let Some(revision) = self.revision else {
                continue;
            };
            if control.stopped
                || control.revision != revision
                || self.last.mix_identities.get(&mix) != Some(&identity)
            {
                continue;
            }
            if self
                .events
                .send(MixerEvent::MasterObserved {
                    mix: mix.clone(),
                    revision,
                    identity,
                    level,
                    muted,
                })
                .is_ok()
            {
                if let Some(master) = self.masters.get_mut(&mix) {
                    master.emitted = Some((level, muted));
                    master.emitted_revision = Some(revision);
                }
            }
        }
        if !obsolete && enqueued && failure.is_none() {
            GraphCycle::Verified(observed_at)
        } else {
            GraphCycle::Unverified
        }
    }
    fn silent_sources(
        &self,
        graph: &GraphSnapshot,
        blocked: &HashSet<SourceId>,
    ) -> HashMap<SourceId, NodeIdentity> {
        self.desired
            .sources
            .iter()
            .filter(|(id, source)| {
                source.kind == SourceKind::Device && source.muted && !blocked.contains(*id)
            })
            .filter_map(|(id, source)| {
                let mut captures = graph
                    .captures
                    .iter()
                    .filter(|capture| capture.node_name == source.node_name);
                let capture = captures.next()?;
                if captures.next().is_some() {
                    return None;
                }
                let silent = self.routes.iter().all(|(key, route)| {
                    if !matches!(key, RouteKey::Cell(owner, _) if owner == id) {
                        return true;
                    }
                    route.applied.as_ref().is_some_and(|(identity, _, muted)| {
                        *muted
                            && graph
                                .owned(&route.name, &route.owner)
                                .is_some_and(|node| node.identity == *identity)
                    })
                });
                silent.then(|| (id.clone(), capture.identity.clone()))
            })
            .collect()
    }
    fn observe_cookie(&mut self, cookie: u32) -> Result<()> {
        if self.cookie.is_some_and(|old| old != cookie) {
            // The OS process handles are ours; stale PipeWire/Pulse IDs are not.
            self.stop_routes()?;
            self.stop_effects()?;
            self.sinks.clear();
            self.persistent.clear();
            self.removed.clear();
            self.masters.clear();
            self.moved.clear();
            self.normalized.clear();
        }
        self.cookie = Some(cookie);
        Ok(())
    }
    fn ensure_sink(
        &mut self,
        graph: &GraphSnapshot,
        name: &str,
        description: &str,
        mix: Option<&Mix>,
        hidden: bool,
    ) -> Result<bool> {
        if let Some(node) = graph.node(name) {
            if hidden != is_hidden_sink(node) {
                // A channel from an earlier version was visible to every
                // program (or the reverse). Replace an owned one; a foreign
                // node of that name stays untouched below.
                let owned = self
                    .sinks
                    .get(name)
                    .map(|handle| handle.owner.clone())
                    .or_else(|| {
                        node.properties
                            .get("openwave.owner")
                            .and_then(Value::as_str)
                            .filter(|owner| !owner.is_empty() && self.backend.created_owner(owner))
                            .map(str::to_owned)
                    })
                    .filter(|owner| graph.owned(name, owner).is_some());
                if let (Some(_), Some(module)) =
                    (owned, number(node.properties.get("pulse.module.id")))
                {
                    log::info!("Recreating channel {name} with hidden={hidden}");
                    self.backend.unload_module(module)?;
                    self.sinks.remove(name);
                    return Ok(false);
                }
            }
            if !hidden && !graph.sinks.contains_key(name) {
                return Err(unavailable(format!(
                    "Sink {name} is not available to Pulse"
                )));
            }
            if let Some(handle) = self.sinks.get_mut(name) {
                if handle.cookie == graph.cookie
                    && node
                        .properties
                        .get("openwave.owner")
                        .and_then(Value::as_str)
                        == Some(handle.owner.as_str())
                    && number(node.properties.get("pulse.module.id")) == Some(handle.module)
                {
                    handle.missing = 0;
                    return Ok(true);
                }
                return Err(identity_error(format!("Foreign sink occupies {name}")));
            }
            if let Some(mix) = mix {
                let previous = self.persistent.get(name).filter(|p| {
                    p.identity == node.identity && definition_matches(node, &p.definition)
                });
                if previous.is_some() {
                    return Ok(true);
                }
                if definition_matches(node, mix) {
                    self.persistent.insert(
                        name.into(),
                        PersistentSink {
                            identity: node.identity.clone(),
                            definition: mix.clone(),
                        },
                    );
                    return Ok(true);
                }
            }
            // A runtime sink left behind by an OpenWave process that ended without
            // its shutdown (crash, kill, logout) carries an owner token this
            // installation recorded. Adopt it instead of leaving every route unbuilt;
            // a same-name sink with any other token stays foreign.
            if let (Some(owner), Some(module)) = (
                node.properties
                    .get("openwave.owner")
                    .and_then(Value::as_str)
                    .filter(|owner| !owner.is_empty() && self.backend.created_owner(owner)),
                number(node.properties.get("pulse.module.id")),
            ) {
                log::info!("Adopting sink {name} left by an earlier OpenWave process");
                self.sinks.insert(
                    name.into(),
                    OwnedSink {
                        cookie: graph.cookie,
                        module,
                        owner: owner.into(),
                        missing: 0,
                    },
                );
                return Ok(true);
            }
            return Err(identity_error(format!(
                "Unproven existing sink {name}; generated configuration has been refreshed. Restart the audio session explicitly to load it."
            )));
        }
        if graph.names.contains_key(name) {
            return Err(identity_error(format!("Ambiguous sink name {name}")));
        }
        if let Some(handle) = self.sinks.get_mut(name) {
            handle.missing = handle.missing.saturating_add(1);
            if handle.missing < 3 {
                return Ok(false);
            }
            // Never unload a handle that no longer has current name+owner evidence.
            self.sinks.remove(name);
        }
        let owner = uuid::Uuid::new_v4().simple().to_string();
        let module = if hidden {
            self.backend.create_hidden_sink(name, description, &owner)?
        } else {
            self.backend.create_sink(name, description, &owner)?
        };
        self.sinks.insert(
            name.into(),
            OwnedSink {
                cookie: graph.cookie,
                module,
                owner,
                missing: 0,
            },
        );
        Ok(false)
    }
    fn sync_capture_mutes(
        &mut self,
        graph: &mut GraphSnapshot,
        errors: &mut Vec<OperationIssue>,
    ) -> Result<()> {
        let names: Vec<String> = self
            .shared
            .control
            .lock()
            .map_err(|_| unavailable("Mixer control lock poisoned"))?
            .capture_requests
            .keys()
            .cloned()
            .collect();
        for name in names {
            // Recheck each binding immediately before dispatch, including after a blocked
            // earlier write; a queued request never inherits replacement ownership.
            let request = {
                let control = self
                    .shared
                    .control
                    .lock()
                    .map_err(|_| unavailable("Mixer control lock poisoned"))?;
                if control.stopped {
                    return Ok(());
                }
                control
                    .capture_requests
                    .get(&name)
                    .filter(|request| {
                        control
                            .bindings
                            .get(&name)
                            .is_some_and(|current| same_binding(current, &request.binding))
                    })
                    .cloned()
            };
            let Some(request) = request else {
                continue;
            };
            let mut captures = graph.captures.iter_mut().filter(|c| c.node_name == name);
            let Some(capture) = captures.next() else {
                continue;
            }; // Keep same-epoch intent while offline.
            if captures.next().is_some() {
                errors.push(issue(&name, "Ambiguous capture identity"));
                continue;
            }
            if request.written.as_ref() == Some(&capture.identity)
                && capture.muted.known() == Some(&request.muted)
            {
                let mut control = self
                    .shared
                    .control
                    .lock()
                    .map_err(|_| unavailable("Mixer control lock poisoned"))?;
                if control.capture_requests.get(&name).is_some_and(|current| {
                    current.muted == request.muted
                        && current.written == request.written
                        && same_binding(&current.binding, &request.binding)
                }) {
                    control.capture_requests.shift_remove(&name);
                }
                continue;
            }
            let result = self.backend.set_capture_mute(capture, request.muted);
            // The graph was sampled before this write, successful or not. It cannot
            // authorize feedback until a later sample confirms this exact incarnation.
            capture.muted = Observation::Unknown(unavailable(
                "Capture mute is awaiting a matching observation",
            ));
            match result {
                Ok(()) => {
                    let mut control = self
                        .shared
                        .control
                        .lock()
                        .map_err(|_| unavailable("Mixer control lock poisoned"))?;
                    if let Some(current) =
                        control.capture_requests.get_mut(&name).filter(|current| {
                            current.muted == request.muted
                                && same_binding(&current.binding, &request.binding)
                        })
                    {
                        current.written = Some(capture.identity.clone());
                    }
                }
                Err(error) => errors.push(issue(&name, error)),
            }
        }
        Ok(())
    }
    fn sync_masters(
        &mut self,
        graph: &GraphSnapshot,
        available: &HashSet<MixId>,
        errors: &mut Vec<OperationIssue>,
    ) -> HashSet<MixId> {
        let mut ready = HashSet::new();
        for (id, mix) in &self.desired.mixes {
            if !available.contains(id) {
                self.masters.remove(id);
                continue;
            }
            let (Some(sink), Some(node)) = (graph.sinks.get(&mix.sink), graph.node(&mix.sink))
            else {
                continue;
            };
            let observed = (sink.level, sink.muted);
            let saved = self
                .desired
                .matrix
                .volumes
                .get(id)
                .map(|s| (s.volume, s.muted));
            let desired = saved.unwrap_or(observed);
            if let Some(master) = self
                .masters
                .get_mut(id)
                .filter(|m| m.identity == node.identity)
            {
                // A controller acknowledgement of our observation is not a new fader edit.
                if master.confirmed
                    && master.emitted == Some(desired)
                    && (observed.0 - desired.0).abs() <= 0.001
                    && observed.1 == desired.1
                {
                    master.requested = desired;
                }
                if master.requested == desired {
                    if master.confirmed {
                        ready.insert(id.clone());
                        if master.emitted != Some(observed)
                            || master.emitted_revision != self.revision
                        {
                            self.pending_masters.push((
                                id.clone(),
                                node.identity.clone(),
                                observed.0,
                                observed.1,
                            ));
                        }
                        continue;
                    }
                    if (observed.0 - desired.0).abs() <= 0.001 && observed.1 == desired.1 {
                        master.confirmed = true;
                        master.restored = true;
                        ready.insert(id.clone());
                        self.pending_masters.push((
                            id.clone(),
                            node.identity.clone(),
                            observed.0,
                            observed.1,
                        ));
                        continue;
                    }
                }
            }
            let restored = self
                .masters
                .get(id)
                .is_some_and(|m| m.identity == node.identity && m.restored);
            match self.backend.set_level(node.id, desired.0, desired.1) {
                Ok(()) => {
                    self.masters.insert(
                        id.clone(),
                        Master {
                            identity: node.identity.clone(),
                            requested: desired,
                            confirmed: false,
                            restored,
                            emitted: None,
                            emitted_revision: None,
                        },
                    );
                    if restored {
                        ready.insert(id.clone());
                    }
                }
                Err(error) => {
                    // A failed edit must not manufacture confirmation on the next observation.
                    self.masters.remove(id);
                    errors.push(issue(format!("master:{id}"), error));
                }
            }
        }
        self.masters
            .retain(|id, _| self.desired.mixes.contains_key(id));
        ready
    }
    fn link_nodes(
        &mut self,
        graph: &mut GraphSnapshot,
        source: &NodeIdentity,
        target: &NodeIdentity,
    ) -> Result<bool> {
        let (Some(source), Some(target)) = (graph.identity(source), graph.identity(target)) else {
            return Ok(false);
        };
        let links = graph.mapped_links(source.id, target.id);
        if links.is_empty() {
            return Ok(false);
        }
        for edge in links {
            if !graph.links.contains(&edge) {
                self.backend.link(edge.0, edge.1)?;
                graph.links.insert(edge);
            }
        }
        Ok(true)
    }
    fn observed_publication(
        &self,
        graph: &GraphSnapshot,
        mix: &MixId,
        key: &RouteKey,
        spec: &RouteSpec,
    ) -> Option<NodeIdentity> {
        let master = self.masters.get(mix)?;
        if !master.confirmed || master.identity != spec.source {
            return None;
        }
        let route = self.routes.get(key).filter(|route| route.spec == *spec)?;
        let output = graph.owned(&route.name, &route.owner)?;
        if output.properties.get("media.class").and_then(Value::as_str) != Some("Audio/Source")
            || !graph
                .ports
                .iter()
                .any(|port| port.node == output.id && port.output)
        {
            return None;
        }
        let (applied, level, muted) = route.applied.as_ref()?;
        if *applied != output.identity || *level != 1.0 || *muted {
            return None;
        }
        let intake = graph.owned(&format!("{}_cap", route.name), &route.owner)?;
        let master_node = graph.identity(&master.identity)?;
        // Inspect before calling route(): a newly requested link is not yet a
        // graph observation. Each capture input must have only its expected
        // master feed, with no external stream summed into the publication.
        graph
            .has_exclusive_feed(master_node.id, intake.id)
            .then(|| output.identity.clone())
    }
    fn drop_route(&mut self, key: &RouteKey) -> Result<()> {
        if let Some(route) = self.routes.get_mut(key) {
            route.child.terminate()?;
        }
        self.routes.remove(key);
        Ok(())
    }
    fn stop_routes(&mut self) -> Result<()> {
        let keys: Vec<_> = self.routes.keys().cloned().collect();
        let mut errors = Vec::new();
        for key in keys {
            if let Err(error) = self.drop_route(&key) {
                errors.push(error.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(unavailable(errors.join("; ")))
        }
    }
    fn drop_effect(&mut self, id: &SourceId) -> Result<()> {
        if let Some(effect) = self.effects.get_mut(id) {
            effect.child.terminate()?;
        }
        self.effects.remove(id); // The private configuration lives exactly as long as its child.
        Ok(())
    }
    fn stop_effects(&mut self) -> Result<()> {
        let ids: Vec<_> = self.effects.keys().cloned().collect();
        let mut errors = Vec::new();
        for id in self.microphone_fx.keys().cloned().collect::<Vec<_>>() {
            if let Err(error) = self.drop_microphone_fx(&id) {
                errors.push(error.to_string());
            }
        }
        for id in ids {
            if let Err(error) = self.drop_effect(&id) {
                errors.push(error.to_string());
            }
        }
        for id in self.plugins.keys().cloned().collect::<Vec<_>>() {
            if let Err(error) = self.drop_plugins(&id) {
                errors.push(error.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(unavailable(errors.join("; ")))
        }
    }
    fn route(
        &mut self,
        graph: &mut GraphSnapshot,
        key: RouteKey,
        spec: RouteSpec,
        name: String,
        level: f64,
        muted: bool,
    ) -> Result<bool> {
        if let Some(route) = self.routes.get_mut(&key)
            && matches!(&key, RouteKey::Cell(_, _))
            && route.spec.source != spec.source
            && route.spec.target == spec.target
            && route.spec.description == spec.description
            && route.child.running()?
        {
            if graph.identity(&route.spec.source).is_none() {
                // The old source and its links are gone. Keep this live send
                // and its gain/mute instead of restarting a loopback process.
                route.spec = spec.clone();
            } else if let RouteKey::Cell(source, _) = &key
                && self.desired.sources.get(source).is_some_and(|desired| {
                    graph.identity(&route.spec.source).is_some_and(|node| {
                        (!self.effects.contains_key(source)
                            && !desired.fx.as_ref().is_some_and(|fx| fx.active())
                            && node.name == effects::fx_node_name(source))
                            || (!self.plugins.contains_key(source)
                                && desired.plugins.iter().all(|entry| entry.bypassed)
                                && node.name == plugins::worker_name(source, desired.kind))
                    })
                })
            {
                // Bypass terminated the owned processor, but this snapshot
                // predates termination. Keep the send and wait for disappearance
                // before linking dry audio; never sum the old and new sources.
                return Ok(false);
            }
        }
        let replace = match self.routes.get_mut(&key) {
            Some(route) => route.spec != spec || !route.child.running()?,
            None => false,
        };
        if replace {
            self.drop_route(&key)?;
        }
        if !self.routes.contains_key(&key) {
            // A retained output can have moved to another selection index while
            // keeping its live node name. Allocate a distinct name for a new
            // branch; never rename or tear down that retained route.
            let name = if matches!(&key, RouteKey::Output(_, _))
                && self.routes.values().any(|route| route.name == name)
            {
                format!("{name}_{}", uuid::Uuid::new_v4().simple())
            } else {
                name
            };
            if graph.names.contains_key(&name) || graph.names.contains_key(&format!("{name}_cap")) {
                return Err(identity_error(format!(
                    "Existing unowned route {name}; waiting for its exact owner to release it"
                )));
            }
            let owner = uuid::Uuid::new_v4().simple().to_string();
            let child = self
                .backend
                .spawn_loopback(&name, &owner, spec.description.as_deref())?;
            self.routes.insert(
                key,
                Route {
                    child,
                    spec,
                    name,
                    owner,
                    applied: None,
                    node: None,
                    missing: 0,
                },
            );
            return Ok(false);
        }
        let route = self.routes.get_mut(&key).expect("inserted route");
        let cap_name = format!("{}_cap", route.name);
        let (Some(node), Some(cap)) = (
            graph.owned(&route.name, &route.owner),
            graph.owned(&cap_name, &route.owner),
        ) else {
            route.node = None;
            route.missing = route.missing.saturating_add(1);
            if route.missing >= 3 {
                self.drop_route(&key)?;
            }
            return Ok(false);
        };
        let node_identity = node.identity.clone();
        let capture_identity = cap.identity.clone();
        let applied = (node_identity.clone(), level, muted);
        route.missing = 0;
        route.node = Some(node.id);
        if route.applied.as_ref() != Some(&applied) {
            self.backend.set_level(node.id, level, muted)?;
            route.applied = Some(applied);
        }
        let spec = route.spec.clone();
        // Always repair links, including on a process that never exited.
        if let Some(target) = &spec.target {
            if !self.link_nodes(graph, &node_identity, target)? {
                return Ok(false);
            }
        }
        self.link_nodes(graph, &spec.source, &capture_identity)
    }
    fn sync_effects(
        &mut self,
        graph: &mut GraphSnapshot,
        errors: &mut Vec<OperationIssue>,
    ) -> Result<HashMap<SourceId, Option<NodeIdentity>>> {
        let desired = self.desired.clone();
        let mut effective = HashMap::new();
        let mut wanted = HashSet::new();
        for (id, source) in &desired.sources {
            if !source.fx.as_ref().is_some_and(|fx| fx.active()) {
                continue;
            }
            effective.insert(id.clone(), None);
            let (raw, observed_channels) = if source.kind == SourceKind::App {
                let name = routing::source_sink_name(id);
                let Some(handle) = self.sinks.get(&name) else {
                    continue;
                };
                let Some(node) = graph.owned(&name, &handle.owner).filter(|node| {
                    handle.cookie == graph.cookie
                        && number(node.properties.get("pulse.module.id")) == Some(handle.module)
                        && graph.intake_available(&name)
                }) else {
                    continue;
                };
                (node.identity.clone(), Some(2))
            } else {
                let captures: Vec<_> = graph
                    .captures
                    .iter()
                    .filter(|c| c.node_name == source.node_name)
                    .collect();
                if captures.len() != 1 {
                    continue;
                }
                let capture = captures[0];
                (capture.identity.clone(), capture.channels)
            };
            let channels = match effects::capture_channels(observed_channels) {
                Ok(channels) => channels,
                Err(error) => {
                    errors.push(issue(format!("fx:{id}"), error));
                    continue;
                }
            };
            wanted.insert(id.clone());
            let mut effect_source = source.clone();
            // Trim/mute/group and persisted channel metadata do not restart a filter.
            effect_source.level = 1.0;
            effect_source.muted = false;
            effect_source.group.clear();
            effect_source.extra.clear();
            effect_source.plugins.clear();
            let spec = EffectSpec {
                raw,
                channels,
                source: effect_source,
            };
            let replace = match self.effects.get_mut(id) {
                Some(effect) => effect.spec != spec || !effect.child.running()?,
                None => false,
            };
            if replace {
                self.drop_effect(id)?;
            }
            if !self.effects.contains_key(id) {
                if self
                    .effect_retry
                    .get(id)
                    .is_some_and(|(old, deadline)| old == &spec && Instant::now() < *deadline)
                {
                    errors.push(issue(
                        format!("fx:{id}"),
                        "Effects unavailable; retrying shortly",
                    ));
                    continue;
                }
                let name = effects::fx_node_name(id);
                if graph.names.contains_key(&name)
                    || graph.names.contains_key(&format!("{name}_cap"))
                {
                    errors.push(issue(
                        format!("fx:{id}"),
                        "Existing unowned filter blocks startup",
                    ));
                    continue;
                }
                self.effect_retry
                    .insert(id.clone(), (spec.clone(), Instant::now() + FX_RETRY));
                let owner = uuid::Uuid::new_v4().simple().to_string();
                let started = (|| -> Result<Effect> {
                    let rendered = effects::render_fx_config(source, channels, &owner)?
                        .ok_or_else(|| {
                            OperationError::invalid("Active effects rendered no filter")
                        })?;
                    let mut config: Value = serde_json::from_str(&rendered)?;
                    let modules = config["context.modules"]
                        .as_array_mut()
                        .ok_or_else(|| OperationError::invalid("Filter modules missing"))?;
                    let filter = modules
                        .iter_mut()
                        .find(|module| module["name"] == "libpipewire-module-filter-chain")
                        .ok_or_else(|| OperationError::invalid("Filter module missing"))?;
                    let props = &mut filter["args"]["capture.props"];
                    props["node.autoconnect"] = json!(false);
                    props["target.object"] = json!(spec.raw.object_serial);
                    let mut file = tempfile::Builder::new()
                        .prefix("openwave-fx-")
                        .suffix(".conf")
                        .tempfile()?;
                    // Pretty, never compact: PipeWire parses module args and
                    // flags in place and writes a NUL one byte past each
                    // value. Compact JSON puts the module's closing brace
                    // there, so every module after the first is swallowed
                    // and the filter never connects (issue #26).
                    serde_json::to_writer_pretty(&mut file, &config)?;
                    file.write_all(b"\n")?;
                    file.flush()?;
                    let child = self.backend.spawn_filter(file.path())?;
                    Ok(Effect {
                        child,
                        _file: file,
                        spec: spec.clone(),
                        owner,
                        name,
                        started: Instant::now(),
                    })
                })();
                match started {
                    Ok(effect) => {
                        self.effects.insert(id.clone(), effect);
                    }
                    Err(error) => {
                        errors.push(issue(format!("fx:{id}"), error));
                        continue;
                    }
                }
            }
            let effect = self.effects.get(id).expect("started effect");
            let name = effect.name.clone();
            let owner = effect.owner.clone();
            let raw = effect.spec.raw.clone();
            let timed_out = effect.started.elapsed() > FX_RETRY;
            let output = graph.owned(&name, &owner).map(|n| n.identity.clone());
            let input = graph
                .owned(&format!("{name}_cap"), &owner)
                .map(|n| n.identity.clone());
            let health = if let (Some(output), Some(input)) = (output, input) {
                self.link_nodes(graph, &raw, &input)
                    .map(|linked| if linked { Some(output) } else { None })
            } else {
                Ok(None)
            };
            match health {
                Ok(Some(output)) => {
                    effective.insert(id.clone(), Some(output));
                }
                other => {
                    let message = match other {
                        Err(error) => error.to_string(),
                        _ => "Effects starting or raw-input link unavailable".into(),
                    };
                    errors.push(issue(format!("fx:{id}"), message));
                    if timed_out {
                        self.drop_effect(id)?;
                    }
                }
            }
        }
        let stale: Vec<_> = self
            .effects
            .keys()
            .filter(|id| !wanted.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            self.drop_effect(&id)?;
        }
        self.effect_retry.retain(|id, _| wanted.contains(id));
        Ok(effective)
    }
    fn reconcile(
        &mut self,
        graph: &mut GraphSnapshot,
        errors: &mut Vec<OperationIssue>,
    ) -> Result<Reconciled> {
        let desired = self.desired.clone();
        let mut silence_blocked = HashSet::new();
        let mut mix_publications = IndexMap::new();
        if self.definitions.as_ref() != Some(&desired.mixes) {
            self.backend.write_definitions(&desired.mixes)?;
            self.definitions = Some(desired.mixes.clone());
        }
        self.sync_capture_mutes(graph, errors)?;
        let mut wanted_sinks: HashSet<String> =
            desired.mixes.values().map(|m| m.sink.clone()).collect();
        let mut available = HashSet::new();
        for (id, mix) in &desired.mixes {
            match self.ensure_sink(graph, &mix.sink, &mix.description, Some(mix), false) {
                Ok(true) => {
                    available.insert(id.clone());
                }
                Ok(false) => {}
                Err(error) => errors.push(issue(format!("mix:{id}"), error)),
            }
        }
        let ready = self.sync_masters(graph, &available, errors);
        let live_streams: HashSet<_> = graph.streams.iter().map(|s| &s.identity).collect();
        self.normalized.retain(|id, _| live_streams.contains(id));
        for stream in &graph.streams {
            let needs_update = self
                .normalized
                .get(&stream.identity)
                .is_none_or(|(old, _)| {
                    old.app_name != stream.app_name
                        || old.node_name != stream.node_name
                        || old.binary != stream.binary
                });
            if needs_update {
                self.normalized.insert(
                    stream.identity.clone(),
                    (stream.clone(), NormalizedStream::new(stream)),
                );
            }
        }
        let mut claims: IndexMap<SourceId, Vec<NodeIdentity>> = desired
            .sources
            .keys()
            .cloned()
            .map(|id| (id, Vec::new()))
            .collect();
        for stream in &graph.streams {
            if let Some((_, normalized)) = self.normalized.get(&stream.identity) {
                if let Some(owner) = self.matcher.owner(normalized) {
                    claims
                        .get_mut(owner)
                        .expect("desired owner")
                        .push(stream.identity.clone());
                }
            }
        }
        let processing: Result<_> = (|| {
            let mut effective = self.sync_effects(graph, errors)?;
            let feeds = self.sync_plugins(graph, errors, &mut effective)?;
            Ok((effective, feeds))
        })();
        // If a worker cannot stop or be verified, silence existing public
        // captures before returning the failure from this reconciliation.
        let unavailable_feeds = HashMap::new();
        let microphone_feeds = processing
            .as_ref()
            .map_or(&unavailable_feeds, |(_, feeds)| feeds);
        self.sync_microphone_fx(graph, microphone_feeds, errors);
        let (effective, _) = processing?;

        // Silencing is a global barrier: even a failed TERM or mute forbids opening
        // another member. Pending DSP and missing exact captures also retire old audio.
        let old_cells: Vec<_> = self
            .routes
            .keys()
            .filter(|key| matches!(key, RouteKey::Cell(_, _)))
            .cloned()
            .collect();
        for key in old_cells {
            let RouteKey::Cell(sid, mid) = &key else {
                unreachable!()
            };
            let source = desired.sources.get(sid);
            let cell = desired.matrix.cells.get(&format!("{sid}.{mid}"));
            let present = cell.is_some();
            let (volume, muted) = cell
                .map(|cell| (cell.volume, cell.muted))
                .unwrap_or((0.0, false));
            let raw_missing = source.is_some_and(|s| {
                s.kind == SourceKind::Device
                    && graph
                        .captures
                        .iter()
                        .filter(|c| c.node_name == s.node_name)
                        .count()
                        != 1
            });
            let fx_missing = effective.get(sid).is_some_and(Option::is_none);
            if source.is_none() || !ready.contains(mid) || !present || raw_missing || fx_missing {
                self.drop_route(&key)?;
                continue;
            }
            let source = source.expect("checked source");
            // A send at 0 % stays in the mix like in Wave Link: its route is kept
            // and muted, so moving through zero never interrupts the audio path.
            if source.muted || muted || source.level <= 0.0 || volume <= 0.0 {
                let route = self.routes.get_mut(&key).expect("existing cell");
                if !route.child.running()? {
                    self.drop_route(&key)?;
                    continue;
                }
                match graph.owned(&route.name, &route.owner) {
                    Some(node) => {
                        let level = volume * source.level;
                        // Cached intent alone cannot prove silence: another client can
                        // unmute the same owned node without changing its identity.
                        if node.muted != Some(true)
                            || route
                                .applied
                                .as_ref()
                                .is_none_or(|(identity, applied, muted)| {
                                    identity != &node.identity || *applied != level || !*muted
                                })
                        {
                            self.backend
                                .set_level(node.id, level, true)
                                .map_err(|error| {
                                    unavailable(format!(
                                        "Cannot silence {sid}; group handover deferred: {error}"
                                    ))
                                })?;
                            route.applied = Some((node.identity.clone(), level, true));
                        }
                        route.node = Some(node.id);
                    }
                    None => {
                        self.drop_route(&key)?;
                    }
                }
            }
        }

        let mut wanted_routes = HashSet::new();
        let mut wanted_moves = HashMap::new();
        for (id, source) in &desired.sources {
            let capture = if source.kind == SourceKind::App {
                let name = routing::source_sink_name(id);
                wanted_sinks.insert(name.clone());
                for stream_id in &claims[id] {
                    wanted_moves.insert(stream_id.clone(), name.clone());
                }
                let hidden = self.backend.hides_channels();
                match self.ensure_sink(graph, &name, &source.name, None, hidden) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        errors.push(issue(format!("source:{id}"), error));
                        continue;
                    }
                }
                for stream_id in &claims[id] {
                    let Some(stream) = graph.streams.iter().find(|s| s.identity == *stream_id)
                    else {
                        continue;
                    };
                    if stream.sink.as_deref() != Some(&name) {
                        let moved = if hidden {
                            self.backend.target_stream(stream, &name)
                        } else {
                            self.backend.move_stream(stream, &name)
                        };
                        match moved {
                            Ok(()) => {
                                let moved = self
                                    .moved
                                    .entry(stream.identity.clone())
                                    .or_insert_with(|| MovedStream {
                                        original: stream
                                            .sink
                                            .clone()
                                            .filter(|s| !s.starts_with("openwave_")),
                                        intake: name.clone(),
                                        absent_once: false,
                                    });
                                moved.intake.clone_from(&name);
                                moved.absent_once = false;
                            }
                            Err(error) => errors.push(issue(
                                format!("stream:{}", stream.identity.object_serial),
                                error,
                            )),
                        }
                    }
                }
                let raw = graph.node(&name).map(|n| n.identity.clone());
                effective.get(id).cloned().unwrap_or(raw)
            } else {
                let mut captures = graph
                    .captures
                    .iter()
                    .filter(|c| c.node_name == source.node_name);
                let raw = captures.next().map(|c| c.identity.clone());
                if captures.next().is_some() {
                    errors.push(issue(format!("source:{id}"), "Ambiguous selected capture"));
                    None
                } else {
                    effective.get(id).cloned().unwrap_or(raw)
                }
            };
            let Some(capture) = capture else {
                continue;
            };
            for (mid, mix) in &desired.mixes {
                if !ready.contains(mid) {
                    continue;
                }
                let Some(cell) = desired.matrix.cells.get(&format!("{id}.{mid}")) else {
                    continue;
                };
                let (volume, muted) = (cell.volume, cell.muted);
                let Some(target) = graph.node(&mix.sink).map(|n| n.identity.clone()) else {
                    continue;
                };
                let key = RouteKey::Cell(id.clone(), mid.clone());
                wanted_routes.insert(key.clone());
                let spec = RouteSpec {
                    source: capture.clone(),
                    target: Some(target),
                    description: None,
                };
                if let Err(error) = self.route(
                    graph,
                    key,
                    spec,
                    routing::cell_route_name(id, mid),
                    volume * source.level,
                    source.muted || muted || source.level <= 0.0 || volume <= 0.0,
                ) {
                    errors.push(issue(format!("cell:{id}.{mid}"), error));
                    silence_blocked.insert(id.clone());
                }
            }
        }
        let preferred_wave = graph
            .outputs
            .iter()
            .filter(|output| {
                routing::eligible_output(output)
                    && output.is_wave
                    && wave_ready(output, &graph.captures, &self.readiness)
            })
            .min_by_key(|output| &output.node_name)
            .map(|output| output.node_name.clone());
        let planned_outputs = routing::resolve_mix_outputs(
            &desired.mixes,
            &desired.matrix,
            &graph.outputs,
            graph.default_sink.as_deref(),
            preferred_wave.as_deref(),
        )?
        .into_iter()
        .map(|(key, output)| (key, output.clone()))
        .collect::<HashMap<_, _>>();
        // Selection indices are presentation order, not connection identity.
        // Preserve a live branch when its physical output remains on this mix.
        let output_keys: Vec<_> = self
            .routes
            .keys()
            .filter(|key| matches!(key, RouteKey::Output(_, _)))
            .cloned()
            .collect();
        let mut moves = Vec::new();
        let mut retired = Vec::new();
        for key in output_keys {
            let RouteKey::Output(mix, _) = &key else {
                unreachable!()
            };
            let route = &self.routes[&key];
            let destination = planned_outputs
                .iter()
                .find_map(|((planned_mix, index), output)| {
                    (planned_mix == mix
                        && ready.contains(mix)
                        && route.spec.target.as_ref() == Some(&output.identity))
                    .then(|| RouteKey::Output(mix.clone(), *index))
                });
            match destination {
                Some(destination) if destination != key => moves.push((key, destination)),
                Some(_) => {}
                None => retired.push(key),
            }
        }
        // Retire old assignments before opening new ones: an output handover must
        // never briefly sum two independent mixes into the same physical device.
        let mut retired_output_names = HashSet::new();
        for key in retired {
            let name = self.routes[&key].name.clone();
            self.drop_route(&key)?;
            retired_output_names.insert(name);
        }
        // Remove all old keys before inserting, so a permutation cannot replace
        // another still-live branch in the map.
        let moved: Vec<_> = moves
            .into_iter()
            .map(|(old, new)| (new, self.routes.remove(&old).expect("planned route")))
            .collect();
        for (key, route) in moved {
            self.routes.insert(key, route);
        }
        for (id, mix) in &desired.mixes {
            if !ready.contains(id) {
                continue;
            }
            let Some(source) = graph.node(&mix.sink).map(|n| n.identity.clone()) else {
                continue;
            };
            let key = RouteKey::Capture(id.clone());
            wanted_routes.insert(key.clone());
            let spec = RouteSpec {
                source: source.clone(),
                target: None,
                description: Some(mix.description.clone()),
            };
            let observed = self.observed_publication(graph, id, &key, &spec);
            match self.route(graph, key, spec, routing::mix_capture_name(id), 1.0, false) {
                Ok(true) => {
                    if let Some(identity) = observed {
                        mix_publications.insert(id.clone(), identity);
                    }
                }
                Ok(false) => {}
                Err(error) => errors.push(issue(format!("capture:{id}"), error)),
            }
            let choices: Vec<&str> = desired
                .matrix
                .outputs
                .get(id)
                .map(|selection| selection.choices().iter().map(String::as_str).collect())
                .unwrap_or_else(|| vec![desired.matrix.output(id)]);
            for (index, choice) in choices.into_iter().enumerate() {
                let _ = choice;
                if let Some(output) = planned_outputs.get(&(id.clone(), index)) {
                    if output.is_wave && !wave_ready(output, &graph.captures, &self.readiness) {
                        continue;
                    }
                    let key = RouteKey::Output(id.clone(), index);
                    wanted_routes.insert(key.clone());
                    let spec = RouteSpec {
                        source: source.clone(),
                        target: Some(output.identity.clone()),
                        description: None,
                    };
                    let name = if index == 0 {
                        format!("openwave_loop_output_{id}")
                    } else {
                        format!("openwave_loop_output_{id}_{index}")
                    };
                    // This pass still contains the old node in its snapshot. Its
                    // owner has acknowledged termination above; use a fresh name
                    // rather than waiting another full discovery pass for reuse.
                    let name = if retired_output_names.contains(&name) {
                        format!("{name}_{}", uuid::Uuid::new_v4().simple())
                    } else {
                        name
                    };
                    if let Err(error) = self.route(graph, key, spec, name, 1.0, false) {
                        errors.push(issue(format!("output:{id}"), error));
                    }
                }
            }
        }
        let stale: Vec<_> = self
            .routes
            .keys()
            .filter(|key| !wanted_routes.contains(*key))
            .cloned()
            .collect();
        for key in stale {
            self.drop_route(&key)?;
        }
        let kept = wanted_sinks.clone();
        wanted_sinks.extend(self.restore_streams(graph, &wanted_moves, &kept, errors, true));
        self.cleanup_sinks(&wanted_sinks, errors, 1)?;
        Ok(Reconciled {
            silence_blocked,
            mix_publications,
        })
    }
    fn restore_streams(
        &mut self,
        graph: &GraphSnapshot,
        wanted: &HashMap<NodeIdentity, String>,
        kept: &HashSet<String>,
        errors: &mut Vec<OperationIssue>,
        attempt_move: bool,
    ) -> HashSet<String> {
        let mut retained = HashSet::new();
        let mut moved: Vec<_> = self
            .moved
            .iter()
            .map(|(id, moved)| (id.clone(), Some(moved.clone())))
            .collect();
        // Stream restore can place a stream on an owned sink without an OpenWave move.
        // It has no recorded original, but must not keep a released sink alive.
        moved.extend(
            graph
                .streams
                .iter()
                .filter(|s| {
                    !self.moved.contains_key(&s.identity)
                        && s.sink.as_deref().is_some_and(|sink| {
                            self.sinks.contains_key(sink) && !kept.contains(sink)
                        })
                })
                .map(|s| (s.identity.clone(), None)),
        );
        for (identity, previous) in moved {
            if wanted.contains_key(&identity) {
                continue;
            }
            let Some(stream) = graph.streams.iter().find(|s| s.identity == identity) else {
                if let Some(record) = self.moved.get_mut(&identity) {
                    let absent = graph.identity(&identity).is_none();
                    if absent && record.absent_once {
                        self.moved.remove(&identity);
                    } else {
                        record.absent_once = absent;
                        retained.insert(record.intake.clone());
                    }
                }
                continue;
            };
            if let Some(record) = self.moved.get_mut(&identity) {
                record.absent_once = false;
            }
            let Some(intake) = stream.sink.as_deref() else {
                if let Some(record) = previous {
                    retained.insert(record.intake);
                }
                continue;
            };
            if !(intake.starts_with("openwave_src_")
                || (self.sinks.contains_key(intake) && !kept.contains(intake)))
            {
                // Retain the original until the final empty-intake check can
                // also rule out a stream that returned between observations.
                if previous.is_some_and(|record| {
                    kept.contains(&record.intake) || !self.sinks.contains_key(&record.intake)
                }) {
                    self.moved.remove(&identity);
                }
                continue;
            }
            // Never restore a stream out of another owner's replacement intake.
            let proven = self.sinks.get(intake).is_some_and(|handle| {
                graph.cookie == handle.cookie && graph.owned(intake, &handle.owner).is_some()
            });
            if !proven {
                errors.push(issue(intake, "Cannot restore from an unproven intake"));
                retained.insert(intake.into());
                continue;
            }
            retained.insert(intake.into());
            if !attempt_move {
                continue;
            }
            let target = previous
                .as_ref()
                .and_then(|record| record.original.as_deref())
                .filter(|s| {
                    !s.starts_with("openwave_")
                        && graph.outputs.iter().filter(|o| o.node_name == *s).count() == 1
                })
                .map(str::to_owned)
                .or_else(|| {
                    match routing::resolve_output_with_wave(
                        "auto",
                        &graph
                            .outputs
                            .iter()
                            .cloned()
                            .map(|mut o| {
                                o.is_wave = false;
                                o
                            })
                            .collect::<Vec<_>>(),
                        graph.default_sink.as_deref(),
                        None,
                    ) {
                        Ok(OutputDecision::Monitor(output)) => Some(output.node_name.clone()),
                        _ => None,
                    }
                });
            let result = target
                .ok_or_else(|| {
                    unavailable(format!(
                        "No eligible non-OpenWave output for {}; move it to another output, then retry",
                        stream.app_name
                    ))
                })
                .and_then(|target| self.backend.move_stream(stream, &target));
            match result {
                Ok(()) => {
                    // A successful Pulse request acknowledges the move, but
                    // the session policy may not have settled its route yet.
                    let record = self.moved.entry(identity).or_insert_with(|| MovedStream {
                        original: None,
                        intake: intake.into(),
                        absent_once: false,
                    });
                    if record.intake != intake {
                        record.intake = intake.into();
                    }
                }
                Err(error) => {
                    errors.push(issue(
                        format!("stream:{}", identity.object_serial),
                        format!("{} remains on {intake}: {error}", stream.app_name),
                    ));
                }
            }
        }
        retained
    }
    fn fresh_cleanup_graph(&mut self, attempts: usize) -> Result<GraphSnapshot> {
        let mut remaining = attempts;
        let graph = loop {
            match self.backend.snapshot() {
                Ok(graph) => break graph,
                Err(error) => {
                    self.pending_masters.clear();
                    self.discovery_error = Some(error.clone());
                    remaining -= 1;
                    if remaining == 0 {
                        return Err(error);
                    }
                    // Exiting captured helpers can disappear between pw-dump and pactl.
                    // Retry the entire observation, never weaken its identity checks.
                    thread::sleep(CLEANUP_SETTLE);
                }
            }
        };
        if self.cookie != Some(graph.cookie) {
            self.pending_masters.clear();
            let error = identity_error(
                "Server identity changed before cleanup; all destructive graph cleanup deferred",
            );
            self.discovery_error = Some(error.clone());
            return Err(error);
        }
        Ok(graph)
    }
    fn cleanup_sinks(
        &mut self,
        wanted: &HashSet<String>,
        errors: &mut Vec<OperationIssue>,
        attempts: usize,
    ) -> Result<bool> {
        let removed: Vec<_> = self
            .removed
            .iter()
            .map(|(name, evidence)| (name.clone(), evidence.clone()))
            .collect();
        for (name, evidence) in removed {
            if wanted.contains(&name) {
                self.removed.remove(&name);
                continue;
            }
            let current = self.fresh_cleanup_graph(attempts)?;
            if let Some(node) = current.node(&name) {
                if node.identity != evidence.identity
                    || !definition_matches(node, &evidence.definition)
                {
                    errors.push(issue(
                        &name,
                        "Persistent sink identity changed; explicit removal refused",
                    ));
                    continue;
                }
                if current
                    .streams
                    .iter()
                    .any(|s| s.sink.as_deref() == Some(&name))
                {
                    errors.push(issue(&name, "Persistent sink still has streams"));
                    continue;
                }
                if let Err(error) = self.backend.destroy_node(node.id) {
                    errors.push(issue(&name, error));
                    continue;
                }
            } else if current.names.contains_key(&name) {
                errors.push(issue(&name, "Ambiguous sink removal refused"));
                continue;
            }
            self.removed.remove(&name);
            self.persistent.remove(&name);
        }
        let mut occupied = false;
        let stale: Vec<_> = self
            .sinks
            .iter()
            .filter(|(name, _)| !wanted.contains(*name))
            .map(|(name, handle)| (name.clone(), handle.clone()))
            .collect();
        for (name, handle) in stale {
            let current = self.fresh_cleanup_graph(attempts)?;
            if let Some(node) = current.node(&name) {
                if current.cookie != handle.cookie
                    || current.owned(&name, &handle.owner).is_none()
                    || number(node.properties.get("pulse.module.id")) != Some(handle.module)
                {
                    errors.push(issue(&name, "Sink owner/module changed; unload refused"));
                    continue;
                }
                let held: Vec<_> = current
                    .streams
                    .iter()
                    .filter(|s| s.sink.as_deref() == Some(&name))
                    .map(|s| s.app_name.as_str())
                    .collect();
                if !held.is_empty() {
                    occupied = true;
                    errors.push(issue(
                        &name,
                        format!(
                            "Intake retained until all streams are restored; move {} to another output, then retry",
                            held.join(", ")
                        ),
                    ));
                    continue;
                }
                if current.incoming_links(node.id).next().is_some() {
                    occupied = true;
                    errors.push(issue(&name, "Intake still has native input links"));
                    continue;
                }
                if let Err(error) = self.backend.unload_module(handle.module) {
                    errors.push(issue(&name, error));
                    continue;
                }
            } else if current.names.contains_key(&name) {
                errors.push(issue(&name, "Ambiguous owned sink; unload refused"));
                continue;
            }
            self.sinks.remove(&name);
            self.moved.retain(|_, record| record.intake != name);
        }
        Ok(occupied)
    }
    fn mix_node<'a>(&self, graph: &'a GraphSnapshot, mix: &Mix) -> Option<&'a GraphNode> {
        let node = graph.node(&mix.sink)?;
        if !graph.sinks.contains_key(&mix.sink) {
            return None;
        }
        let owned = self.sinks.get(&mix.sink).is_some_and(|handle| {
            handle.cookie == graph.cookie
                && graph.owned(&mix.sink, &handle.owner).is_some()
                && number(node.properties.get("pulse.module.id")) == Some(handle.module)
        });
        let persistent = self.persistent.get(&mix.sink).is_some_and(|evidence| {
            evidence.identity == node.identity && definition_matches(node, &evidence.definition)
        });
        if owned || persistent {
            Some(node)
        } else {
            None
        }
    }
    fn meter_targets(
        &self,
        graph: &GraphSnapshot,
        errors: &mut Vec<OperationIssue>,
    ) -> Vec<MeterTarget> {
        let mut targets = Vec::new();
        let mut raw_identities = HashSet::new();
        for (id, source) in &self.desired.sources {
            if source.kind == SourceKind::Device {
                let captures: Vec<_> = graph
                    .captures
                    .iter()
                    .filter(|c| c.node_name == source.node_name)
                    .collect();
                if captures.len() == 1 {
                    let capture = captures[0];
                    match effects::capture_channels(capture.channels) {
                        Ok(channels) => {
                            targets.push(MeterTarget {
                                key: format!("src:{id}"),
                                node_name: capture.node_name.clone(),
                                identity: capture.identity.clone(),
                                raw: true,
                                channels,
                            });
                            raw_identities.insert(capture.identity.clone());
                        }
                        Err(error) => errors.push(issue(format!("src:{id}"), error)),
                    }
                }
            } else {
                let name = routing::source_sink_name(id);
                if let Some(handle) = self.sinks.get(&name) {
                    if let Some(node) = graph.owned(&name, &handle.owner) {
                        targets.push(MeterTarget {
                            key: format!("src:{id}"),
                            node_name: name,
                            identity: node.identity.clone(),
                            raw: false,
                            channels: 2,
                        });
                    }
                }
            }
        }
        // Readiness cannot wait for a matrix binding or the output route it gates.
        for capture in &graph.captures {
            if wave_name(&capture.node_name)
                && !raw_identities.contains(&capture.identity)
                && graph.node(&capture.node_name).is_some()
            {
                match effects::capture_channels(capture.channels) {
                    Ok(channels) => targets.push(MeterTarget {
                        key: format!("raw:{}", capture.identity.object_serial),
                        node_name: capture.node_name.clone(),
                        identity: capture.identity.clone(),
                        raw: true,
                        channels,
                    }),
                    Err(error) => errors.push(issue(&capture.node_name, error)),
                }
            }
        }
        for (id, mix) in &self.desired.mixes {
            if let Some(node) = self.mix_node(graph, mix) {
                targets.push(MeterTarget {
                    key: format!("mix:{id}"),
                    node_name: mix.sink.clone(),
                    identity: node.identity.clone(),
                    raw: false,
                    channels: 2,
                });
            }
        }
        targets.retain(|target| {
            let proven = graph.identity(&target.identity).is_some_and(|node|
                text(node.properties.get("object.serial")).as_deref() == Some(target.identity.object_serial.as_str()));
            if !proven { errors.push(issue(&target.key, "Meter unavailable: actual node object.serial missing; node ID cannot authorize a pw-cat target")); }
            proven
        });
        targets
    }
    fn teardown(&mut self) -> Result<()> {
        if self.cookie.is_none()
            && self.sinks.is_empty()
            && self.routes.is_empty()
            && self.effects.is_empty()
            && self.plugins.is_empty()
            && self.microphone_fx.is_empty()
        {
            return Ok(());
        }
        let mut errors = Vec::new();
        if let Err(error) = self.stop_routes() {
            errors.push(issue("routes", error));
        }
        if let Err(error) = self.stop_effects() {
            errors.push(issue("effects", error));
        }
        if !self.routes.is_empty()
            || !self.effects.is_empty()
            || !self.plugins.is_empty()
            || !self.microphone_fx.is_empty()
        {
            return Err(unavailable(
                errors
                    .iter()
                    .map(|e| format!("{}: {}", e.target, e.message))
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        // Shutdown never removes persistent definitions, only proven runtime modules.
        self.removed.clear();
        let wanted = HashMap::new();
        let kept = HashSet::new();
        let mut restoration_errors = Vec::new();
        for attempt in 0..=CLEANUP_ATTEMPTS {
            let graph = match self.fresh_cleanup_graph(CLEANUP_ATTEMPTS) {
                Ok(graph) => graph,
                Err(error) => {
                    errors.push(issue("cleanup", error));
                    return Err(unavailable(
                        errors
                            .iter()
                            .map(|e| format!("{}: {}", e.target, e.message))
                            .collect::<Vec<_>>()
                            .join("; "),
                    ));
                }
            };
            // After the final move request, reserve one observation for
            // verification so its acknowledgement cannot end cleanup early.
            let attempt_move = attempt < CLEANUP_ATTEMPTS;
            let mut observed_errors = Vec::new();
            let retained =
                self.restore_streams(&graph, &wanted, &kept, &mut observed_errors, attempt_move);
            if attempt_move || retained.is_empty() {
                restoration_errors = observed_errors;
            } else {
                restoration_errors.extend(observed_errors);
            }
            if retained.is_empty() || !attempt_move {
                let mut cleanup_errors = Vec::new();
                let occupied =
                    match self.cleanup_sinks(&retained, &mut cleanup_errors, CLEANUP_ATTEMPTS) {
                        Ok(occupied) => occupied,
                        Err(error) => {
                            cleanup_errors.push(issue("cleanup", error));
                            false
                        }
                    };
                if !occupied || !attempt_move {
                    let mut retained: Vec<_> = retained.into_iter().collect();
                    retained.sort_unstable();
                    restoration_errors.extend(
                        retained
                            .into_iter()
                            .map(|name| issue(name, "Waiting for confirmed stream restoration")),
                    );
                    errors.extend(restoration_errors);
                    errors.extend(cleanup_errors);
                    break;
                }
            }
            thread::sleep(CLEANUP_SETTLE);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(unavailable(
                errors
                    .iter()
                    .map(|e| format!("{}: {}", e.target, e.message))
                    .collect::<Vec<_>>()
                    .join("; "),
            ))
        }
    }
}

fn bool_prop(node: &GraphNode, key: &str, value: bool) -> bool {
    node.properties.get(key).is_some_and(|v| {
        v.as_bool() == Some(value) || v.as_str() == Some(if value { "true" } else { "false" })
    })
}
fn definition_matches(node: &GraphNode, mix: &Mix) -> bool {
    if node.name != mix.sink || node.properties.contains_key("pulse.module.id") {
        return false;
    }
    let marker = crate::setup::mix_definition_token(mix);
    if node
        .properties
        .get("openwave.mix-id")
        .and_then(Value::as_str)
        == Some(mix.id.as_str())
        && node
            .properties
            .get("openwave.definition")
            .and_then(Value::as_str)
            == Some(marker.as_str())
    {
        return true;
    }
    // Bounded upgrade evidence from the old generated definition, not a name sweep.
    node.properties.get("factory.name").and_then(Value::as_str) == Some("support.null-audio-sink")
        && node.properties.get("media.name").and_then(Value::as_str) == Some(mix.sink.as_str())
        && node
            .properties
            .get("node.description")
            .and_then(Value::as_str)
            == Some(mix.description.as_str())
        && node.properties.get("media.class").and_then(Value::as_str) == Some("Audio/Sink")
        && node.properties.get("audio.position") == Some(&json!(["FL", "FR"]))
        && bool_prop(node, "object.linger", true)
        && bool_prop(node, "monitor.channel-volumes", true)
        && bool_prop(node, "state.restore-props", false)
        && number(node.properties.get("priority.session")) == Some(0)
}
fn wave_ready(
    output: &OutputSnapshot,
    captures: &[CaptureSnapshot],
    readiness: &CaptureReadiness,
) -> bool {
    fn stem<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
        name.strip_prefix(prefix)
            .and_then(|s| s.rsplit_once('.').map(|(stem, _)| stem))
    }
    let Some(output_stem) = stem(&output.node_name, "alsa_output.") else {
        return false;
    };
    let mut matching = captures
        .iter()
        .filter(|capture| stem(&capture.node_name, "alsa_input.") == Some(output_stem));
    let Some(capture) = matching.next() else {
        return false;
    };
    matching.next().is_none() && readiness.ready(&capture.identity)
}
