//! Network audio between explicitly configured OpenWave peers.
mod diagnostics;
pub mod identity;
mod packet_trace;
mod pcm;
mod priority;
pub mod remote;
pub mod session;
pub mod transport;

use crate::paths::RuntimePaths;
use diagnostics::{RouteBlockEnd, RouteBlockObservation, RouteBlockReason};
use openwave_core::{
    model::{AppSnapshot, ErrorCode, MixId, NodeIdentity, OperationError, Result, SourceId},
    wavecast::{
        DATAGRAM_BYTES, Enqueue, FRAMES_PER_PACKET, MAX_STREAMS, MediaPacket, Playout, Receiver,
        SAMPLE_RATE,
    },
};
use packet_trace::{PacketTrace, ReceivePath};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use transport::Peer;

const PROTOCOL: &str = "openwave-pcm-v1";
const WITNESS_AGE: Duration = Duration::from_secs(3);
const ROUTE_CHECK: Duration = Duration::from_millis(100);
const LINK_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const BLOCK_INTERVAL: Duration =
    Duration::from_micros(FRAMES_PER_PACKET as u64 * 1_000_000 / SAMPLE_RATE as u64);
const CAPTURE_BLOCKS_PER_TICK: usize = 4;
// Bound late catch-up to 20 ms of packets across all five lanes.
const READY_DATAGRAM_LIMIT: usize = 8 * MAX_STREAMS;

/// Explicit mix-to-channel assignments for one paired peer. Ordering is the
/// wire lane assignment and does not change until the connection is replaced.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPlan {
    pub send: Vec<MixId>,
    pub receive: Vec<ReceiveMix>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveMix {
    pub remote_mix: MixId,
    pub input: SourceId,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    protocol: String,
    send: Vec<MixId>,
    receive: Vec<MixId>,
}

impl AudioPlan {
    fn offer(&self) -> Result<Offer> {
        let distinct = |len, unique| len <= MAX_STREAMS && unique == len;
        if self.send.is_empty() && self.receive.is_empty()
            || !distinct(
                self.send.len(),
                self.send.iter().collect::<HashSet<_>>().len(),
            )
            || !distinct(
                self.receive.len(),
                self.receive
                    .iter()
                    .map(|lane| &lane.input)
                    .collect::<HashSet<_>>()
                    .len(),
            )
            || !distinct(
                self.receive.len(),
                self.receive
                    .iter()
                    .map(|lane| &lane.remote_mix)
                    .collect::<HashSet<_>>()
                    .len(),
            )
        {
            return Err(OperationError::invalid(
                "Wave Cast requires unique mixes and receive channels, with up to five per direction",
            ));
        }
        Ok(Offer {
            protocol: PROTOCOL.into(),
            send: self.send.clone(),
            receive: self
                .receive
                .iter()
                .map(|lane| lane.remote_mix.clone())
                .collect(),
        })
    }

    fn ports(&self, snapshot: &AppSnapshot) -> Result<Ports> {
        self.observed_ports(snapshot).map_err(Into::into)
    }

    fn observed_ports(&self, snapshot: &AppSnapshot) -> Result<Ports, PortsError> {
        if self
            .send
            .iter()
            .any(|mix| !snapshot.desired.mixes.contains_key(mix))
        {
            return Err(PortsError::Invalid("A selected Wave Cast mix was removed"));
        }
        // Forbid configured direct returns even while the receive channel or
        // send is muted. A scene/mute change cannot silently enable feedback.
        for lane in &self.receive {
            if !snapshot
                .desired
                .sources
                .get(&lane.input)
                .is_some_and(|source| source.is_wavecast_input())
            {
                return Err(PortsError::Invalid(
                    "Wave Cast requires an exclusive receive channel",
                ));
            }
            if self
                .send
                .iter()
                .any(|mix| snapshot.desired.matrix.cell(&lane.input, mix).volume > 0.0)
            {
                return Err(PortsError::Invalid(
                    "A received Wave Cast channel is routed back to the same peer",
                ));
            }
        }
        let Some(witness) = &snapshot.wavecast_routes else {
            return Err(PortsError::Unavailable(RouteBlockObservation {
                reason: RouteBlockReason::MissingWitness,
                witness_age: None,
            }));
        };
        let age = witness.observed_at.elapsed();
        let unavailable = |reason| {
            PortsError::Unavailable(RouteBlockObservation {
                reason,
                witness_age: Some(age),
            })
        };
        if age > WITNESS_AGE {
            return Err(unavailable(RouteBlockReason::StaleWitness));
        }
        Ok(Ports {
            outbound: self
                .send
                .iter()
                .enumerate()
                .map(|(lane, mix)| {
                    witness
                        .publications
                        .get(mix)
                        .cloned()
                        .ok_or_else(|| unavailable(RouteBlockReason::MissingPublication(lane)))
                })
                .collect::<Result<_, PortsError>>()?,
            inbound: self
                .receive
                .iter()
                .enumerate()
                .map(|(lane, receive)| {
                    witness
                        .inputs
                        .get(&receive.input)
                        .cloned()
                        .ok_or_else(|| unavailable(RouteBlockReason::MissingInput(lane)))
                })
                .collect::<Result<_, PortsError>>()?,
        })
    }
}

#[derive(Clone, Copy)]
enum PortsError {
    Invalid(&'static str),
    Unavailable(RouteBlockObservation),
}

impl From<PortsError> for OperationError {
    fn from(error: PortsError) -> Self {
        match error {
            PortsError::Invalid(message) => Self::invalid(message),
            PortsError::Unavailable(observation) => Self::unavailable(match observation.reason {
                RouteBlockReason::MissingWitness | RouteBlockReason::StaleWitness => {
                    "Wave Cast audio routes are not current"
                }
                RouteBlockReason::MissingPublication(_) | RouteBlockReason::MissingInput(_) => {
                    "A selected Wave Cast audio endpoint is unavailable"
                }
            }),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Ports {
    outbound: Vec<NodeIdentity>,
    inbound: Vec<NodeIdentity>,
}

#[derive(Clone, Debug, Default)]
pub struct AudioStats {
    pub sent: u64,
    pub received: u64,
    pub lost_at_playout: u64,
    pub unavailable_playback_pipe: u64,
    pub discarded_datagrams: u64,
    pub malformed_datagrams: u64,
    pub unassigned_datagrams: u64,
    /// Ordered by the inbound wire lane negotiated at the start of the session.
    pub receive_lanes: [ReceiveLaneStats; MAX_STREAMS],
}

#[derive(Clone, Debug, Default)]
pub struct ReceiveLaneStats {
    pub accepted: u64,
    pub duplicate: u64,
    pub late: u64,
    pub too_far_ahead: u64,
    pub concealed: u64,
    pub rebuffered: u64,
    /// Packets discarded to remove standing receive latency.
    pub trimmed: u64,
    pub peak_queue: usize,
}

impl AudioStats {
    fn record_enqueue(&mut self, stream: u8, outcome: Enqueue, buffered: usize) {
        let lane = &mut self.receive_lanes[usize::from(stream)];
        match outcome {
            Enqueue::Queued => {
                lane.accepted += 1;
                lane.peak_queue = lane.peak_queue.max(buffered);
                self.received += 1;
                return;
            }
            Enqueue::Duplicate => lane.duplicate += 1,
            Enqueue::Late => lane.late += 1,
            Enqueue::TooFarAhead => lane.too_far_ahead += 1,
        }
        self.discarded_datagrams += 1;
    }

    fn record_concealment(&mut self, stream: usize) {
        self.receive_lanes[stream].concealed += 1;
        self.lost_at_playout += 1;
    }
}

/// Run a bidirectional authenticated audio session for the supplied route
/// assignments. Call from an owned background Tokio worker, never GTK's or
/// the controller's event loop. The caller retains the QUIC endpoint.
pub async fn run_audio(
    peer: &Peer,
    paths: &RuntimePaths,
    plan: &AudioPlan,
    snapshot: impl Fn() -> Arc<AppSnapshot>,
    cancel: &AtomicBool,
) -> Result<AudioStats> {
    run_audio_notifying(peer, paths, plan, snapshot, cancel, || {}, |_| {}).await
}

pub(super) async fn run_audio_notifying(
    peer: &Peer,
    paths: &RuntimePaths,
    plan: &AudioPlan,
    snapshot: impl Fn() -> Arc<AppSnapshot>,
    cancel: &AtomicBool,
    started: impl FnOnce(),
    report: impl FnMut(&AudioStats),
) -> Result<AudioStats> {
    let result = run_audio_inner(peer, paths, plan, snapshot, cancel, started, report).await;
    peer.close("OpenWave audio session ended");
    result
}

async fn run_audio_inner(
    peer: &Peer,
    paths: &RuntimePaths,
    plan: &AudioPlan,
    snapshot: impl Fn() -> Arc<AppSnapshot>,
    cancel: &AtomicBool,
    started: impl FnOnce(),
    mut report: impl FnMut(&AudioStats),
) -> Result<AudioStats> {
    let cancelled = || cancel.load(Ordering::Acquire);
    if cancelled() {
        return Err(OperationError::new(
            ErrorCode::Cancelled,
            "Wave Cast cancelled",
        ));
    }
    // Callers drive this future on a dedicated current-thread runtime, so the
    // promotion applies only to the Wave Cast engine thread.
    match priority::promote_current_thread() {
        priority::Promotion::Realtime(level) => {
            log::info!("Wave Cast engine thread uses SCHED_FIFO priority {level}")
        }
        priority::Promotion::Nice(level) => {
            log::info!("Wave Cast engine thread uses nice {level}")
        }
        priority::Promotion::Unchanged(reason) => {
            log::info!("Wave Cast engine thread keeps its scheduling: {reason}")
        }
    }
    let offer = plan.offer()?;
    let ports = plan.ports(&snapshot())?;
    if peer
        .max_datagram_size()
        .is_none_or(|size| size < DATAGRAM_BYTES)
    {
        return Err(OperationError::unavailable(
            "The peer path cannot carry Wave Cast audio datagrams",
        ));
    }
    peer.send_control(&serde_json::to_vec(&offer)?)
        .await
        .map_err(transport_error)?;
    let remote: Offer =
        serde_json::from_slice(&peer.receive_control().await.map_err(transport_error)?)?;
    if remote.protocol != PROTOCOL || remote.send != offer.receive || remote.receive != offer.send {
        return Err(OperationError::invalid(
            "Wave Cast mix assignments do not match at the two peers",
        ));
    }
    if plan.ports(&snapshot())? != ports {
        return Err(route_changed());
    }
    let raw = crate::audio::pw_cat_raw_supported()?;
    let capture_mode = pcm::CaptureMode::detect(raw && !ports.outbound.is_empty());
    let mut diagnostics = diagnostics::PcmDiagnostics::from_env(capture_mode);
    let mut packet_trace = PacketTrace::from_env();
    let mut capture = ports
        .outbound
        .iter()
        .map(|target| pcm::Capture::spawn(paths, target, capture_mode))
        .collect::<Result<Vec<_>>>()?;
    let mut playback = ports
        .inbound
        .iter()
        .map(|target| pcm::Playback::spawn(paths, target, raw))
        .collect::<Result<Vec<_>>>()?;
    if plan.ports(&snapshot())? != ports {
        return Err(route_changed());
    }
    started();
    let mut stats = AudioStats::default();
    report(&stats);
    let mut recv = Receiver::new();
    let mut sequence = [0u32; MAX_STREAMS];
    let mut tick = tokio::time::interval(BLOCK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut checked = Instant::now();
    let mut last_reported = checked;
    let mut unobserved_since = None;
    let silence = [[0.0; 2]; FRAMES_PER_PACKET];
    loop {
        tokio::select! {
            biased;
            deadline = tick.tick() => {
                let wake_lag = (!playback.is_empty() || diagnostics.is_some()).then(|| {
                    tokio::time::Instant::now().saturating_duration_since(deadline)
                });
                if cancelled() {
                    if let Some(diagnostics) = &mut diagnostics {
                        diagnostics.route_gate_end(Instant::now(), RouteBlockEnd::Cancelled);
                    }
                    return Ok(stats);
                }
                if checked.elapsed() >= ROUTE_CHECK {
                    checked = Instant::now();
                    match plan.observed_ports(&snapshot()) {
                        Ok(current) if current == ports => {
                            if unobserved_since.take().is_some() && let Some(diagnostics) = &mut diagnostics {
                                diagnostics.route_gate_end(checked, RouteBlockEnd::Recovered);
                            }
                        }
                        Ok(_) => {
                            if let Some(diagnostics) = &mut diagnostics {
                                diagnostics.route_gate_end(checked, RouteBlockEnd::IdentityChanged);
                            }
                            return Err(route_changed());
                        }
                        Err(PortsError::Unavailable(observation)) => {
                            let since = unobserved_since.get_or_insert(checked);
                            let timed_out = since.elapsed() >= WITNESS_AGE;
                            if let Some(diagnostics) = &mut diagnostics {
                                diagnostics.route_gate_blocked(checked, observation);
                            }
                            if timed_out {
                                if let Some(diagnostics) = &mut diagnostics {
                                    diagnostics.route_gate_end(checked, RouteBlockEnd::TimedOut);
                                }
                                return Err(PortsError::Unavailable(observation).into());
                            }
                        }
                        Err(error) => {
                            if let Some(diagnostics) = &mut diagnostics {
                                diagnostics.route_gate_end(checked, RouteBlockEnd::InvalidRoute);
                            }
                            return Err(error.into());
                        }
                    }
                    if checked.duration_since(last_reported) >= LINK_SAMPLE_INTERVAL {
                        report(&stats);
                        last_reported = checked;
                    }
                }
                for (slot, input) in capture.iter_mut().enumerate() {
                    // PipeWire batches several media packets per graph quantum.
                    // Bound the work on a burst so receives and playout still run.
                    let mut completed = 0;
                    for _ in 0..CAPTURE_BLOCKS_PER_TICK {
                        let Some(samples) = input.next()? else { break };
                        completed += 1;
                        let number = sequence[slot];
                        sequence[slot] = number.wrapping_add(1);
                        if let Some(diagnostics) = &mut diagnostics {
                            diagnostics.capture(slot, number, &samples);
                        }
                        let mut traced = packet_trace.as_mut().and_then(|trace| trace.packet(slot, number));
                        if let Some(packet) = &mut traced {
                            packet.captured();
                        }
                        if unobserved_since.is_some() {
                            if let Some(packet) = &mut traced {
                                packet.route_discarded();
                            }
                            if let Some(diagnostics) = &mut diagnostics {
                                diagnostics.route_gate_discarded(slot, number);
                            }
                            continue;
                        }
                        let packet = MediaPacket { stream: slot as u8, sequence: number, samples };
                        let bytes = packet.encode().map_err(|error| OperationError::invalid(error.to_string()))?;
                        let free_bytes = traced.as_ref().map(|_| peer.datagram_send_buffer_space());
                        let offered = peer.send_datagram(&bytes);
                        if let Some((mut packet, free_bytes)) = traced.zip(free_bytes) {
                            packet.offered(free_bytes, offered.is_ok());
                        }
                        offered.map_err(transport_error)?;
                        stats.sent += 1;
                    }
                    if let (Some(diagnostics), Some(wake_lag)) = (&mut diagnostics, wake_lag) {
                        diagnostics.capture_poll(
                            slot, sequence[slot], completed, input.partial_bytes(), wake_lag,
                        );
                    }
                }
                let mut drained = DatagramRead::Idle;
                if unobserved_since.is_none() && !playback.is_empty() && let Some(wake_lag) = wake_lag {
                    drained = drain_ready_datagrams(
                        wake_lag,
                        || peer.try_read_datagram(),
                        &mut recv,
                        playback.len(),
                        &mut stats,
                        packet_trace.as_mut(),
                    )?;
                    if matches!(drained, DatagramRead::PeerClosed) {
                        return Ok(stats);
                    }
                }
                for (slot, output) in playback.iter_mut().enumerate() {
                    let observing = unobserved_since.is_none();
                    for attempt in 0..pcm::PLAYBACK_LEAD_BLOCKS {
                        if observing {
                            let (needs_block, queued_bytes) = output.needs_block()?;
                            if let (0, Some(diagnostics)) = (attempt, diagnostics.as_mut()) {
                                diagnostics.write_progress(slot, output.pending_bytes());
                                if let (Some(queued_bytes), Some(wake_lag)) = (queued_bytes, wake_lag) {
                                    diagnostics.pipe_lead(slot, queued_bytes, wake_lag);
                                }
                            }
                            if !needs_block {
                                break;
                            }
                        }
                        let playout_position = if diagnostics.is_some()
                            || packet_trace.as_ref().is_some_and(|trace| trace.traces_lane(slot))
                        {
                            recv.playout_position(slot as u8).ok()
                        } else {
                            None
                        };
                        let state = recv.playout(slot as u8).map_err(|error| OperationError::invalid(error.to_string()))?;
                        if let Ok(trimmed) = recv.trimmed_packets(slot as u8) {
                            stats.receive_lanes[slot].trimmed = trimmed;
                        }
                        if !observing {
                            break;
                        }
                        let block = match &state {
                            Playout::Audio(samples) => samples,
                            Playout::Waiting => &silence,
                            Playout::Concealed => {
                                if let (Some((Some(sequence), buffered)), Some(wake_lag)) =
                                    (playout_position, wake_lag)
                                    && let Some(mut packet) = packet_trace
                                        .as_mut()
                                        .and_then(|trace| trace.packet(slot, sequence))
                                {
                                    packet.concealed(buffered, wake_lag, &drained);
                                }
                                stats.record_concealment(slot);
                                &silence
                            }
                            Playout::Rebuffering => {
                                stats.receive_lanes[slot].rebuffered += 1;
                                &silence
                            }
                        };
                        let written = output.write(block)?;
                        if let Some(diagnostics) = &mut diagnostics {
                            diagnostics.playback(
                                slot, block, &state, playout_position, output.pending_bytes(),
                            );
                        }
                        if !written {
                            stats.unavailable_playback_pipe += 1;
                            break;
                        }
                    }
                }
            }
            result = peer.read_datagram() => {
                if matches!(
                    receive_datagram(
                        result,
                        &mut recv,
                        playback.len(),
                        &mut stats,
                        packet_trace.as_mut().map(|trace| (trace, ReceivePath::Async)),
                    )?,
                    DatagramRead::PeerClosed
                ) {
                    if let Some(diagnostics) = &mut diagnostics {
                        diagnostics.route_gate_end(Instant::now(), RouteBlockEnd::PeerClosed);
                    }
                    return Ok(stats);
                }
            }
        }
    }
}

enum DatagramRead {
    Packet,
    Idle,
    PeerClosed,
}

fn drain_ready_datagrams(
    wake_lag: Duration,
    mut read: impl FnMut() -> transport::Result<Option<Vec<u8>>>,
    receiver: &mut Receiver,
    lanes: usize,
    stats: &mut AudioStats,
    mut trace: Option<&mut PacketTrace>,
) -> Result<DatagramRead> {
    if wake_lag < 2 * BLOCK_INTERVAL {
        return Ok(DatagramRead::Idle);
    }

    // The biased timer branch can run before the datagram branch after a
    // delayed wake. Admit ready packets before those sequences can expire.
    for _ in 0..READY_DATAGRAM_LIMIT {
        match receive_datagram(
            read(),
            receiver,
            lanes,
            stats,
            trace
                .as_deref_mut()
                .map(|trace| (trace, ReceivePath::Timer)),
        )? {
            DatagramRead::Packet => {}
            other => return Ok(other),
        }
    }
    Ok(DatagramRead::Packet)
}

fn receive_datagram(
    result: transport::Result<Option<Vec<u8>>>,
    receiver: &mut Receiver,
    lanes: usize,
    stats: &mut AudioStats,
    trace: Option<(&mut PacketTrace, ReceivePath)>,
) -> Result<DatagramRead> {
    let bytes = match result {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(DatagramRead::Idle),
        Err(transport::TransportError::PeerClosed) => return Ok(DatagramRead::PeerClosed),
        Err(error) => return Err(transport_error(error)),
    };
    match MediaPacket::decode(&bytes) {
        Ok(packet) if usize::from(packet.stream) < lanes => {
            let stream = packet.stream;
            let sequence = packet.sequence;
            match receiver.enqueue(packet) {
                Ok(outcome) => {
                    let buffered = receiver
                        .buffered_packets(stream)
                        .map_err(|error| OperationError::invalid(error.to_string()))?;
                    stats.record_enqueue(stream, outcome, buffered);
                    if let Some((trace, path)) = trace
                        && let Some(mut packet) = trace.packet(usize::from(stream), sequence)
                    {
                        packet.received(path, outcome, buffered);
                    }
                }
                Err(_) => {
                    stats.malformed_datagrams += 1;
                    stats.discarded_datagrams += 1;
                }
            }
        }
        Ok(_) => {
            stats.unassigned_datagrams += 1;
            stats.discarded_datagrams += 1;
        }
        Err(_) => {
            stats.malformed_datagrams += 1;
            stats.discarded_datagrams += 1;
        }
    }
    Ok(DatagramRead::Packet)
}

fn route_changed() -> OperationError {
    OperationError::new(
        ErrorCode::Identity,
        "A Wave Cast node was replaced or the PipeWire server restarted",
    )
}

fn transport_error(error: transport::TransportError) -> OperationError {
    OperationError::unavailable(format!("Wave Cast transport: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        model::{DesiredState, LevelState, Mix, Source, SourceKind, WaveCastRoutes},
        wavecast::PRE_ROLL_PACKETS,
    };

    #[test]
    fn late_playout_drains_ready_packets_but_still_conceals_a_missing_sequence() {
        let mut stats = AudioStats::default();
        let mut receiver = Receiver::new();
        let pcm = |sequence: u32| {
            let level = (sequence + 1) as f32 / 32.0;
            [[level, -level]; FRAMES_PER_PACKET]
        };
        let bytes = |sequence| {
            MediaPacket {
                stream: 0,
                sequence,
                samples: pcm(sequence),
            }
            .encode()
            .unwrap()
            .to_vec()
        };
        let next = PRE_ROLL_PACKETS as u32;
        for sequence in 0..next {
            receive_datagram(
                Ok(Some(bytes(sequence))),
                &mut receiver,
                1,
                &mut stats,
                None,
            )
            .unwrap();
        }
        for _ in 0..next {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        for sequence in 0..next {
            assert_eq!(receiver.playout(0), Ok(Playout::Audio(pcm(sequence))));
        }

        assert!(matches!(
            drain_ready_datagrams(
                BLOCK_INTERVAL,
                || panic!("ordinary wakes do not drain before playout"),
                &mut receiver,
                1,
                &mut stats,
                None,
            ),
            Ok(DatagramRead::Idle)
        ));
        let mut ready = [bytes(next), bytes(next + 2)].into_iter();
        assert!(matches!(
            drain_ready_datagrams(
                2 * BLOCK_INTERVAL,
                || Ok(ready.next()),
                &mut receiver,
                1,
                &mut stats,
                None,
            ),
            Ok(DatagramRead::Idle)
        ));
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(pcm(next))));
        assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(pcm(next + 2))));
        assert_eq!(stats.received, u64::from(next) + 2);
        assert_eq!(stats.discarded_datagrams, 0);
    }

    #[test]
    fn receive_counters_preserve_totals_and_lane_queue_peaks() {
        let mut stats = AudioStats::default();
        stats.record_enqueue(0, Enqueue::Queued, 1);
        stats.record_enqueue(0, Enqueue::Queued, 2);
        stats.record_enqueue(1, Enqueue::Queued, 1);
        stats.record_enqueue(0, Enqueue::Queued, 1);
        stats.record_enqueue(1, Enqueue::Duplicate, 1);
        stats.record_enqueue(1, Enqueue::Late, 0);
        stats.record_enqueue(0, Enqueue::TooFarAhead, 0);
        stats.record_concealment(0);
        stats.record_concealment(0);
        stats.record_concealment(1);

        let first = &stats.receive_lanes[0];
        let second = &stats.receive_lanes[1];
        assert_eq!(stats.received, first.accepted + second.accepted);
        assert_eq!(
            stats.discarded_datagrams,
            first.too_far_ahead + second.duplicate + second.late
        );
        assert_eq!(stats.lost_at_playout, first.concealed + second.concealed);
        assert_eq!((first.peak_queue, second.peak_queue), (2, 1));
        assert_eq!((first.accepted, second.accepted), (3, 1));
        assert_eq!(
            (first.too_far_ahead, second.duplicate, second.late),
            (1, 1, 1)
        );
        assert_eq!((first.concealed, second.concealed), (2, 1));
    }

    #[test]
    fn receive_channels_require_live_exclusive_intakes_and_cannot_feed_the_same_peer() {
        let mix = MixId::new("program").unwrap();
        let input = SourceId::new("wavecast_input").unwrap();
        let mut source = Source::wavecast_input("Peer mix".into());
        source.id = input.clone();
        let mut desired = DesiredState::default();
        desired.sources.insert(input.clone(), source);
        let mut output = Mix::new("Program".into());
        output.id = mix.clone();
        desired.mixes.insert(mix.clone(), output);
        let plan = AudioPlan {
            send: vec![mix.clone()],
            receive: vec![ReceiveMix {
                remote_mix: mix.clone(),
                input: input.clone(),
            }],
        };
        let node = |serial: u32| NodeIdentity {
            server_cookie: 12,
            object_serial: serial.to_string(),
        };
        let mut snapshot = AppSnapshot {
            desired: Arc::new(desired),
            wavecast_routes: Some(Arc::new(WaveCastRoutes {
                observed_at: Instant::now(),
                publications: [(mix.clone(), node(20))].into_iter().collect(),
                inputs: [(input.clone(), node(30))].into_iter().collect(),
            })),
            ..Default::default()
        };
        assert!(plan.ports(&snapshot).is_ok());
        let current_witness = snapshot.wavecast_routes.clone();

        Arc::make_mut(&mut snapshot.desired).matrix.cells.insert(
            format!("{input}.{mix}"),
            LevelState {
                volume: 0.5,
                muted: true,
                extra: Default::default(),
            },
        );
        assert_eq!(
            plan.ports(&snapshot).err().unwrap().code,
            ErrorCode::Invalid
        );
        let desired = Arc::make_mut(&mut snapshot.desired);
        desired.matrix.cells.clear();
        desired.sources.insert(
            input,
            Source::new("Ordinary application".into(), SourceKind::App),
        );
        assert_eq!(
            plan.ports(&snapshot).err().unwrap().code,
            ErrorCode::Invalid
        );
        snapshot.wavecast_routes = None;
        assert_eq!(
            OperationError::from(plan.ports(&snapshot).err().unwrap()).code,
            ErrorCode::Invalid
        );
        Arc::make_mut(&mut snapshot.desired).sources.insert(
            plan.receive[0].input.clone(),
            Source::wavecast_input("Peer mix".into()),
        );
        let missing = plan.observed_ports(&snapshot).err().unwrap();
        assert!(matches!(
            missing,
            PortsError::Unavailable(RouteBlockObservation {
                reason: RouteBlockReason::MissingWitness,
                witness_age: None,
            })
        ));
        assert_eq!(OperationError::from(missing).code, ErrorCode::Unavailable);

        snapshot.wavecast_routes = current_witness.clone();
        let witness = Arc::make_mut(snapshot.wavecast_routes.as_mut().unwrap());
        witness.observed_at = Instant::now() - WITNESS_AGE - Duration::from_secs(1);
        assert!(matches!(
            plan.observed_ports(&snapshot),
            Err(PortsError::Unavailable(RouteBlockObservation {
                reason: RouteBlockReason::StaleWitness,
                witness_age: Some(age),
            })) if age > WITNESS_AGE
        ));

        snapshot.wavecast_routes = current_witness.clone();
        Arc::make_mut(snapshot.wavecast_routes.as_mut().unwrap())
            .publications
            .clear();
        assert!(matches!(
            plan.observed_ports(&snapshot),
            Err(PortsError::Unavailable(RouteBlockObservation {
                reason: RouteBlockReason::MissingPublication(0),
                witness_age: Some(age),
            })) if age <= WITNESS_AGE
        ));

        snapshot.wavecast_routes = current_witness;
        Arc::make_mut(snapshot.wavecast_routes.as_mut().unwrap())
            .inputs
            .clear();
        let missing_input = plan.observed_ports(&snapshot).err().unwrap();
        assert!(matches!(
            missing_input,
            PortsError::Unavailable(RouteBlockObservation {
                reason: RouteBlockReason::MissingInput(0),
                witness_age: Some(age),
            }) if age <= WITNESS_AGE
        ));
        assert_eq!(
            OperationError::from(missing_input).message,
            "A selected Wave Cast audio endpoint is unavailable"
        );
    }
}
