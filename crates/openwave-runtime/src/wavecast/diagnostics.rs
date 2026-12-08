//! Opt-in PCM boundary observations. Keep audio samples and logging I/O out of
//! the stored events and emit bounded evidence after the audio loop exits.
use super::{BLOCK_INTERVAL, CAPTURE_BLOCKS_PER_TICK, pcm::CaptureMode};
use openwave_core::wavecast::{FRAMES_PER_PACKET, MAX_STREAMS, Playout, StereoBlock};
use rustix::time::{ClockId, clock_gettime};
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const HISTORY_LIMIT: usize = 32;
const EARLY_EVENTS: usize = 4;
const MAX_ROUTE_GATE_INTERVALS: usize = 32;
const ZERO_THRESHOLD: f32 = 1e-8;
const LOW_PIPE_BYTES: u64 = (2 * FRAMES_PER_PACKET * 2 * size_of::<f32>()) as u64;
const CAPTURE_BOUNDARY: &str = "capture";
const PLAYOUT_BOUNDARY: &str = "playout";

pub(super) fn monotonic_anchor() -> (Instant, i128) {
    // Match relative event timestamps to PipeWire's monotonic clock.
    let before = Instant::now();
    let monotonic = clock_gettime(ClockId::Monotonic);
    (
        before + before.elapsed() / 2,
        i128::from(monotonic.tv_sec) * 1_000_000_000 + i128::from(monotonic.tv_nsec),
    )
}

pub(super) struct PcmDiagnostics {
    started: Instant,
    started_monotonic_ns: i128,
    started_unix_us: u128,
    captured: [Boundary; MAX_STREAMS],
    capture_mode: CaptureMode,
    capture_pipe: [CaptureLane; MAX_STREAMS],
    submitted: [Boundary; MAX_STREAMS],
    playback: [PlaybackLane; MAX_STREAMS],
    route_gates: RouteGates,
}

struct History<T> {
    events: VecDeque<T>,
    total: u64,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            events: VecDeque::with_capacity(HISTORY_LIMIT),
            total: 0,
        }
    }
}

impl<T> History<T> {
    fn push(&mut self, event: T) {
        if self.events.len() == HISTORY_LIMIT {
            self.events.remove(EARLY_EVENTS);
        }
        self.events.push_back(event);
        self.total += 1;
    }

    fn omitted(&self) -> u64 {
        self.total - self.events.len() as u64
    }
}

#[derive(Default)]
struct CaptureLane {
    last_ready_us: Option<u128>,
    idle_polls: u64,
    idle_since_ready: u64,
    partial_polls: u64,
    budget_hits: u64,
    completed_blocks: u64,
    max_gap_us: u128,
    max_wake_lag_us: u128,
    gaps: History<CaptureGap>,
}

struct CaptureGap {
    start_us: u128,
    end_us: u128,
    next_sequence: u32,
    completed: usize,
    partial_bytes: usize,
    idle_polls: u64,
    max_wake_lag_us: u128,
}

impl CaptureLane {
    fn poll(
        &mut self,
        at_us: u128,
        next_sequence: u32,
        completed: usize,
        partial_bytes: usize,
        wake_lag: Duration,
    ) {
        // The capture child may need several graph cycles to start. Timing is
        // measured only after it has delivered its first complete block.
        self.completed_blocks += completed as u64;
        self.budget_hits += u64::from(completed == CAPTURE_BLOCKS_PER_TICK);
        let Some(previous) = self.last_ready_us else {
            if completed > 0 {
                self.last_ready_us = Some(at_us);
            }
            return;
        };
        self.max_wake_lag_us = self.max_wake_lag_us.max(wake_lag.as_micros());
        self.partial_polls += u64::from(partial_bytes > 0);
        if completed == 0 {
            self.idle_polls += 1;
            self.idle_since_ready += 1;
            return;
        }
        let gap_us = at_us - previous;
        self.max_gap_us = self.max_gap_us.max(gap_us);
        if gap_us >= (3 * BLOCK_INTERVAL).as_micros() {
            self.gaps.push(CaptureGap {
                start_us: previous,
                end_us: at_us,
                next_sequence,
                completed,
                partial_bytes,
                idle_polls: self.idle_since_ready,
                max_wake_lag_us: self.max_wake_lag_us,
            });
        }
        self.last_ready_us = Some(at_us);
        self.idle_since_ready = 0;
        self.max_wake_lag_us = 0;
    }

    fn emit(&self, output: &mut impl Write, lane: usize) {
        if self.last_ready_us.is_none() {
            return;
        }
        let _ = writeln!(
            output,
            "WAVECAST_PCM_CAPTURE_COUNTS lane={lane} completed_blocks={} idle_polls={} partial_polls={} budget_hits={} max_gap_us={} gap_count={} omitted={}",
            self.completed_blocks,
            self.idle_polls,
            self.partial_polls,
            self.budget_hits,
            self.max_gap_us,
            self.gaps.total,
            self.gaps.omitted(),
        );
        for gap in &self.gaps.events {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_CAPTURE_GAP lane={lane} start_us={} end_us={} next_sequence={} completed={} partial_bytes={} idle_polls={} max_wake_lag_us={}",
                gap.start_us,
                gap.end_us,
                gap.next_sequence,
                gap.completed,
                gap.partial_bytes,
                gap.idle_polls,
                gap.max_wake_lag_us,
            );
        }
    }
}

#[derive(Default)]
struct PlaybackLane {
    lead: History<PipeLead>,
    fill: History<ReceiverFill>,
    active_fill: Option<ReceiverFill>,
    stalls: History<WriteStall>,
    active_stall: Option<WriteStall>,
}

struct PipeLead {
    at_us: u128,
    queued_bytes: u64,
    deadline_lag_us: u128,
}

struct ReceiverFill {
    start_us: u128,
    end_us: u128,
    first_frame: u64,
    first_sequence: Option<u32>,
    last_sequence: Option<u32>,
    queued_packets: usize,
    waiting_blocks: u64,
    concealed_blocks: u64,
    rebuffering_blocks: u64,
}

struct WriteStall {
    start_us: u128,
    end_us: u128,
    first_frame: u64,
    initial_pending_bytes: usize,
    remaining_bytes: usize,
    flush_checks: u64,
}

impl PlaybackLane {
    fn receiver_fill(
        &mut self,
        state: &Playout,
        position: (Option<u32>, usize),
        first_frame: u64,
        at_us: u128,
    ) {
        let (sequence, queued_packets) = position;
        if matches!(state, Playout::Audio(_)) {
            self.end_fill();
            return;
        }
        let fill = self.active_fill.get_or_insert(ReceiverFill {
            start_us: at_us,
            end_us: at_us,
            first_frame,
            first_sequence: sequence,
            last_sequence: sequence,
            queued_packets,
            waiting_blocks: 0,
            concealed_blocks: 0,
            rebuffering_blocks: 0,
        });
        fill.end_us = at_us;
        fill.last_sequence = sequence;
        match state {
            Playout::Waiting => fill.waiting_blocks += 1,
            Playout::Concealed => fill.concealed_blocks += 1,
            Playout::Rebuffering => fill.rebuffering_blocks += 1,
            Playout::Audio(_) => unreachable!("audio ends a fill run"),
        }
    }

    fn end_fill(&mut self) {
        if let Some(fill) = self.active_fill.take() {
            self.fill.push(fill);
        }
    }

    fn emit(&self, output: &mut impl Write, lane: usize) {
        for event in &self.lead.events {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_LOW_LEAD lane={lane} at_us={} queued_bytes={} deadline_lag_us={}",
                event.at_us, event.queued_bytes, event.deadline_lag_us,
            );
        }
        for fill in &self.fill.events {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_RECEIVER_FILL lane={lane} start_us={} end_us={} first_frame={} first_sequence={:?} last_sequence={:?} queued_packets={} waiting_blocks={} concealed_blocks={} rebuffering_blocks={}",
                fill.start_us,
                fill.end_us,
                fill.first_frame,
                fill.first_sequence,
                fill.last_sequence,
                fill.queued_packets,
                fill.waiting_blocks,
                fill.concealed_blocks,
                fill.rebuffering_blocks,
            );
        }
        for (stall, terminal) in self
            .stalls
            .events
            .iter()
            .map(|stall| (stall, false))
            .chain(self.active_stall.iter().map(|stall| (stall, true)))
        {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_WRITE_STALL lane={lane} start_us={} end_us={} first_frame={} initial_pending_bytes={} remaining_bytes={} flush_checks={} terminal={terminal}",
                stall.start_us,
                stall.end_us,
                stall.first_frame,
                stall.initial_pending_bytes,
                stall.remaining_bytes,
                stall.flush_checks,
            );
        }
    }
}

impl PcmDiagnostics {
    pub(super) fn from_env(capture_mode: CaptureMode) -> Option<Self> {
        (std::env::var("OPENWAVE_WAVECAST_PCM_DIAGNOSTICS").as_deref() == Ok("1")).then(|| {
            let (started, started_monotonic_ns) = monotonic_anchor();
            Self {
                started,
                started_monotonic_ns,
                started_unix_us: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros(),
                captured: Default::default(),
                capture_mode,
                capture_pipe: Default::default(),
                submitted: Default::default(),
                playback: Default::default(),
                route_gates: RouteGates::new(),
            }
        })
    }

    pub(super) fn capture(&mut self, lane: usize, sequence: u32, samples: &StereoBlock) {
        self.captured[lane].observe(
            samples,
            Some(sequence),
            false,
            self.started.elapsed().as_micros(),
        );
    }

    pub(super) fn capture_poll(
        &mut self,
        lane: usize,
        next_sequence: u32,
        completed: usize,
        partial_bytes: usize,
        wake_lag: Duration,
    ) {
        self.capture_pipe[lane].poll(
            self.started.elapsed().as_micros(),
            next_sequence,
            completed,
            partial_bytes,
            wake_lag,
        );
    }

    pub(super) fn playback(
        &mut self,
        lane: usize,
        samples: &StereoBlock,
        state: &Playout,
        position: Option<(Option<u32>, usize)>,
        pending_bytes: usize,
    ) {
        let at_us = self.started.elapsed().as_micros();
        let boundary = &mut self.submitted[lane];
        let playback = &mut self.playback[lane];
        let first_frame = boundary.runs.next_frame;
        if boundary.runs.saw_signal
            && let Some(position) = position
        {
            playback.receiver_fill(state, position, first_frame, at_us);
        }
        boundary.observe(samples, None, !matches!(state, Playout::Audio(_)), at_us);
        if pending_bytes != 0 {
            // needs_block flushes the previous block before allowing another.
            playback.active_stall = Some(WriteStall {
                start_us: at_us,
                end_us: at_us,
                first_frame,
                initial_pending_bytes: pending_bytes,
                remaining_bytes: pending_bytes,
                flush_checks: 0,
            });
        }
    }

    pub(super) fn write_progress(&mut self, lane: usize, pending_bytes: usize) {
        let playback = &mut self.playback[lane];
        if let Some(stall) = &mut playback.active_stall {
            stall.remaining_bytes = pending_bytes;
            stall.flush_checks += 1;
            if pending_bytes == 0
                && let Some(mut stall) = playback.active_stall.take()
            {
                stall.end_us = self.started.elapsed().as_micros();
                playback.stalls.push(stall);
            }
        }
    }

    pub(super) fn pipe_lead(&mut self, lane: usize, queued_bytes: u64, deadline_lag: Duration) {
        if self.submitted[lane].runs.saw_signal
            && queued_bytes < LOW_PIPE_BYTES
            && deadline_lag >= 2 * BLOCK_INTERVAL
        {
            self.playback[lane].lead.push(PipeLead {
                at_us: self.started.elapsed().as_micros(),
                queued_bytes,
                deadline_lag_us: deadline_lag.as_micros(),
            });
        }
    }

    pub(super) fn route_gate_blocked(&mut self, at: Instant, observation: RouteBlockObservation) {
        for playback in &mut self.playback {
            playback.end_fill();
        }
        self.route_gates
            .blocked(at.duration_since(self.started).as_micros(), observation);
    }

    pub(super) fn route_gate_end(&mut self, at: Instant, outcome: RouteBlockEnd) {
        self.route_gates
            .end(at.duration_since(self.started).as_micros(), outcome);
    }

    pub(super) fn route_gate_discarded(&mut self, lane: usize, sequence: u32) {
        if let Some(active) = &mut self.route_gates.active {
            active.discarded[lane].observe(sequence);
        }
    }
}

impl Drop for PcmDiagnostics {
    fn drop(&mut self) {
        let ended = Instant::now();
        self.route_gate_end(ended, RouteBlockEnd::SessionEnded);
        let end_us = ended.duration_since(self.started).as_micros();
        let mut events = 0;
        for lane in 0..MAX_STREAMS {
            events += self.captured[lane].finish() + self.submitted[lane].finish();
            let playback = &mut self.playback[lane];
            playback.end_fill();
            if let Some(stall) = &mut playback.active_stall {
                stall.end_us = end_us;
            }
            events += playback.lead.events.len()
                + playback.fill.events.len()
                + playback.stalls.events.len()
                + usize::from(playback.active_stall.is_some());
            events += self.capture_pipe[lane].gaps.events.len();
        }
        let mut output = io::stderr().lock();
        let _ = writeln!(
            output,
            "WAVECAST_PCM_DIAGNOSTICS start_unix_us={} start_monotonic_ns={} events={events}",
            self.started_unix_us, self.started_monotonic_ns,
        );
        if self
            .capture_pipe
            .iter()
            .any(|lane| lane.completed_blocks > 0)
        {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_CAPTURE_MODE mode={}",
                self.capture_mode.label()
            );
        }
        for lane in 0..MAX_STREAMS {
            let captured = &self.captured[lane];
            let submitted = &self.submitted[lane];
            let playback = &self.playback[lane];
            captured.emit(&mut output, CAPTURE_BOUNDARY, lane);
            self.capture_pipe[lane].emit(&mut output, lane);
            submitted.emit(&mut output, PLAYOUT_BOUNDARY, lane);
            playback.emit(&mut output, lane);
            if captured.history.total
                + submitted.history.total
                + playback.lead.total
                + playback.fill.total
                + playback.stalls.total
                > 0
            {
                let _ = writeln!(
                    output,
                    "WAVECAST_PCM_HISTORY lane={lane} capture_omitted={} playout_omitted={} low_lead_omitted={} receiver_fill_omitted={} write_stall_omitted={}",
                    captured.history.omitted(),
                    submitted.history.omitted(),
                    playback.lead.omitted(),
                    playback.fill.omitted(),
                    playback.stalls.omitted(),
                );
            }
        }
        self.route_gates.emit(&mut output);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteBlockReason {
    MissingWitness,
    StaleWitness,
    MissingPublication(usize),
    MissingInput(usize),
}

impl RouteBlockReason {
    fn trace_label(self) -> (&'static str, Option<usize>) {
        match self {
            Self::MissingWitness => ("missing_witness", None),
            Self::StaleWitness => ("stale_witness", None),
            Self::MissingPublication(lane) => ("missing_publication", Some(lane)),
            Self::MissingInput(lane) => ("missing_input", Some(lane)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct RouteBlockObservation {
    pub(super) reason: RouteBlockReason,
    pub(super) witness_age: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteBlockEnd {
    ReasonChanged,
    Recovered,
    TimedOut,
    IdentityChanged,
    InvalidRoute,
    Cancelled,
    PeerClosed,
    SessionEnded,
}

impl RouteBlockEnd {
    fn trace_label(self) -> &'static str {
        match self {
            Self::ReasonChanged => "reason_changed",
            Self::Recovered => "recovered",
            Self::TimedOut => "timed_out",
            Self::IdentityChanged => "identity_changed",
            Self::InvalidRoute => "invalid_route",
            Self::Cancelled => "cancelled",
            Self::PeerClosed => "peer_closed",
            Self::SessionEnded => "session_ended",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RouteDiscards {
    count: u64,
    first_sequence: u32,
    next_sequence: u32,
}

impl RouteDiscards {
    fn observe(&mut self, sequence: u32) {
        if self.count == 0 {
            self.first_sequence = sequence;
        }
        self.count += 1;
        self.next_sequence = sequence.wrapping_add(1);
    }

    fn append(&mut self, later: Self) {
        if later.count > 0 {
            if self.count == 0 {
                self.first_sequence = later.first_sequence;
            }
            self.count += later.count;
            self.next_sequence = later.next_sequence;
        }
    }
}

struct OpenRouteBlock {
    start_us: u128,
    observation: RouteBlockObservation,
    discarded: [RouteDiscards; MAX_STREAMS],
}

struct RouteBlock {
    open: OpenRouteBlock,
    end_us: u128,
    outcome: RouteBlockEnd,
}

struct RouteGates {
    active: Option<OpenRouteBlock>,
    intervals: Vec<RouteBlock>,
    omitted: u64,
    totals: [RouteDiscards; MAX_STREAMS],
}

impl RouteGates {
    fn new() -> Self {
        Self {
            active: None,
            intervals: Vec::with_capacity(MAX_ROUTE_GATE_INTERVALS),
            omitted: 0,
            totals: Default::default(),
        }
    }

    fn blocked(&mut self, at_us: u128, observation: RouteBlockObservation) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.observation.reason == observation.reason)
        {
            return;
        }
        self.end(at_us, RouteBlockEnd::ReasonChanged);
        self.active = Some(OpenRouteBlock {
            start_us: at_us,
            observation,
            discarded: Default::default(),
        });
    }

    fn end(&mut self, end_us: u128, outcome: RouteBlockEnd) {
        let Some(open) = self.active.take() else {
            return;
        };
        for (total, discarded) in self.totals.iter_mut().zip(open.discarded) {
            total.append(discarded);
        }
        let closed = RouteBlock {
            open,
            end_us,
            outcome,
        };
        if self.intervals.len() < MAX_ROUTE_GATE_INTERVALS {
            self.intervals.push(closed);
        } else {
            // Preserve the first intervals and the final outcome even when
            // repeated gaps exhaust the event history.
            self.intervals[MAX_ROUTE_GATE_INTERVALS - 1] = closed;
            self.omitted += 1;
        }
    }

    fn emit(&self, output: &mut impl Write) {
        if self.intervals.is_empty() {
            return;
        }
        for interval in &self.intervals {
            let OpenRouteBlock {
                start_us,
                observation,
                discarded,
            } = &interval.open;
            let (reason, endpoint_lane) = observation.reason.trace_label();
            let witness_age_us = observation.witness_age.map(|age| age.as_micros());
            let _ = writeln!(
                output,
                "WAVECAST_ROUTE_GATE start_us={start_us} end_us={} reason={reason} witness_age_us={witness_age_us:?} endpoint_lane={endpoint_lane:?} outcome={}",
                interval.end_us,
                interval.outcome.trace_label()
            );
            for (lane, range) in discarded
                .iter()
                .enumerate()
                .filter(|(_, range)| range.count > 0)
            {
                let _ = writeln!(
                    output,
                    "WAVECAST_ROUTE_GATE_DISCARDS start_us={start_us} lane={lane} packets={} first_sequence={} next_sequence={}",
                    range.count, range.first_sequence, range.next_sequence
                );
            }
        }
        let _ = writeln!(
            output,
            "WAVECAST_ROUTE_GATE_SUMMARY recorded_intervals={} omitted_intervals={}",
            self.intervals.len(),
            self.omitted
        );
        for (lane, range) in self
            .totals
            .iter()
            .enumerate()
            .filter(|(_, range)| range.count > 0)
        {
            let _ = writeln!(
                output,
                "WAVECAST_ROUTE_GATE_TOTAL lane={lane} packets={} first_sequence={} next_sequence={}",
                range.count, range.first_sequence, range.next_sequence
            );
        }
    }
}

#[derive(Default)]
struct Boundary {
    runs: ZeroRuns,
    history: History<Gap>,
    terminal: Option<Gap>,
}

impl Boundary {
    fn observe(
        &mut self,
        samples: &StereoBlock,
        sequence: Option<u32>,
        receiver_fill: bool,
        at_us: u128,
    ) {
        if let Some(gap) = self.runs.observe(samples, sequence, receiver_fill, at_us) {
            self.history.push(gap);
        }
    }

    fn finish(&mut self) -> usize {
        self.terminal = self.runs.end_run();
        self.history.events.len() + usize::from(self.terminal.is_some())
    }

    fn emit(&self, output: &mut impl Write, boundary: &str, lane: usize) {
        for (gap, terminal) in self
            .history
            .events
            .iter()
            .map(|gap| (gap, false))
            .chain(self.terminal.iter().map(|gap| (gap, true)))
        {
            let _ = writeln!(
                output,
                "WAVECAST_PCM_ZERO_RUN boundary={boundary} lane={lane} at_us={} first_frame={} frames={} receiver_fill_frames={} capture_sequence={:?} terminal={terminal}",
                gap.at_us, gap.first_frame, gap.frames, gap.receiver_fill_frames, gap.sequence,
            );
        }
    }
}

#[derive(Default)]
struct ZeroRuns {
    next_frame: u64,
    saw_signal: bool,
    run: Option<Gap>,
}

struct Gap {
    first_frame: u64,
    frames: u64,
    receiver_fill_frames: u64,
    at_us: u128,
    sequence: Option<u32>,
}

impl ZeroRuns {
    fn observe(
        &mut self,
        samples: &StereoBlock,
        sequence: Option<u32>,
        receiver_fill: bool,
        at_us: u128,
    ) -> Option<Gap> {
        let mut completed = None;
        for stereo in samples {
            if stereo.iter().all(|sample| sample.abs() < ZERO_THRESHOLD) {
                if self.saw_signal {
                    let gap = self.run.get_or_insert(Gap {
                        first_frame: self.next_frame,
                        frames: 0,
                        receiver_fill_frames: 0,
                        at_us,
                        sequence,
                    });
                    gap.frames += 1;
                    gap.receiver_fill_frames += u64::from(receiver_fill);
                }
            } else {
                self.saw_signal = true;
                if let Some(gap) = self.end_run() {
                    completed = Some(gap);
                }
            }
            self.next_frame += 1;
        }
        completed
    }

    fn end_run(&mut self) -> Option<Gap> {
        self.run
            .take()
            .filter(|gap| gap.frames >= FRAMES_PER_PACKET as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_gaps_exclude_startup_and_keep_the_poll_context() {
        let mut lane = CaptureLane::default();
        lane.poll(0, 0, 0, 128, Duration::from_millis(8));
        lane.poll(10_000, 1, 1, 0, Duration::ZERO);
        lane.poll(12_500, 1, 0, 128, Duration::from_millis(1));
        lane.poll(16_000, 1, 0, 128, Duration::from_millis(2));
        lane.poll(20_000, 5, CAPTURE_BLOCKS_PER_TICK, 0, Duration::ZERO);
        lane.poll(22_500, 6, 1, 0, Duration::ZERO);

        assert_eq!(lane.completed_blocks, 6);
        assert_eq!(lane.idle_polls, 2);
        assert_eq!(lane.partial_polls, 2);
        assert_eq!(lane.budget_hits, 1);
        assert_eq!(lane.max_gap_us, 10_000);
        assert_eq!(lane.gaps.total, 1);
        let gap = &lane.gaps.events[0];
        assert_eq!((gap.start_us, gap.end_us), (10_000, 20_000));
        assert_eq!(gap.next_sequence, 5);
        assert_eq!(gap.completed, CAPTURE_BLOCKS_PER_TICK);
        assert_eq!(gap.idle_polls, 2);
        assert_eq!(gap.max_wake_lag_us, 2_000);
    }

    #[test]
    fn tracks_one_quantum_across_pcm_blocks_and_attributes_receiver_fill() {
        let mut detector = ZeroRuns::default();
        let silent = [[0.0; 2]; FRAMES_PER_PACKET];
        assert!(detector.observe(&silent, None, true, 0).is_none());
        let mut left = silent;
        left[..16].fill([0.25, -0.5]);
        let mut right = [[0.25, -0.5]; FRAMES_PER_PACKET];
        right[..32].fill([0.0; 2]);
        assert!(detector.observe(&left, Some(1), false, 10).is_none());
        assert!(detector.observe(&silent, None, true, 20).is_none());
        let gap = detector.observe(&right, None, false, 30).unwrap();
        assert_eq!(gap.first_frame, (FRAMES_PER_PACKET + 16) as u64);
        assert_eq!(gap.frames, 256);
        assert_eq!(gap.receiver_fill_frames, FRAMES_PER_PACKET as u64);
        assert_eq!(gap.at_us, 10);
        assert_eq!(gap.sequence, Some(1));
    }

    #[test]
    fn retains_late_and_terminal_gaps_after_exhausting_the_old_prefix() {
        let mut boundary = Boundary::default();
        let signal = [[0.25, -0.5]; FRAMES_PER_PACKET];
        let silent = [[0.0; 2]; FRAMES_PER_PACKET];
        boundary.observe(&signal, None, false, 0);
        let total = HISTORY_LIMIT + 10;
        for index in 0..total {
            boundary.observe(&silent, None, true, (2 * index + 1) as u128);
            boundary.observe(&signal, None, false, (2 * index + 2) as u128);
        }
        let end_us = (2 * total + 1) as u128;
        boundary.observe(&silent, None, true, end_us);
        assert_eq!(boundary.finish(), HISTORY_LIMIT + 1);
        assert_eq!(boundary.history.omitted(), 10);
        assert_eq!(boundary.history.events[EARLY_EVENTS - 1].at_us, 7);
        let latest = boundary.history.events.back().unwrap();
        assert_eq!(latest.at_us, end_us - 2);
        assert_eq!(
            latest.first_frame,
            ((2 * total - 1) * FRAMES_PER_PACKET) as u64
        );
        let terminal = boundary.terminal.unwrap();
        assert_eq!(terminal.at_us, end_us);
        assert_eq!(terminal.frames, FRAMES_PER_PACKET as u64);
        assert_eq!(terminal.receiver_fill_frames, terminal.frames);
    }

    #[test]
    fn route_gate_records_reason_changes_and_wrapping_sequence_ranges() {
        let mut gates = RouteGates::new();
        let stale = |seconds| RouteBlockObservation {
            reason: RouteBlockReason::StaleWitness,
            witness_age: Some(Duration::from_secs(seconds)),
        };
        gates.blocked(10, stale(4));
        gates.active.as_mut().unwrap().discarded[0].observe(u32::MAX);
        gates.blocked(20, stale(5));
        gates.active.as_mut().unwrap().discarded[0].observe(0);
        gates.blocked(
            30,
            RouteBlockObservation {
                reason: RouteBlockReason::MissingInput(2),
                witness_age: Some(Duration::from_millis(100)),
            },
        );
        gates.active.as_mut().unwrap().discarded[0].observe(1);
        gates.end(40, RouteBlockEnd::Recovered);

        let mut output = Vec::new();
        gates.emit(&mut output);
        let trace = String::from_utf8(output).unwrap();
        assert!(trace.contains("start_us=10 end_us=30 reason=stale_witness witness_age_us=Some(4000000) endpoint_lane=None outcome=reason_changed"));
        assert!(
            trace
                .contains("start_us=10 lane=0 packets=2 first_sequence=4294967295 next_sequence=1")
        );
        assert!(trace.contains("start_us=30 end_us=40 reason=missing_input witness_age_us=Some(100000) endpoint_lane=Some(2) outcome=recovered"));
        assert!(trace.contains(
            "WAVECAST_ROUTE_GATE_TOTAL lane=0 packets=3 first_sequence=4294967295 next_sequence=2"
        ));
    }

    #[test]
    fn route_gate_keeps_terminal_outcome_and_exact_totals_after_log_cap() {
        let mut gates = RouteGates::new();
        let missing = RouteBlockObservation {
            reason: RouteBlockReason::MissingWitness,
            witness_age: None,
        };
        for sequence in 0..MAX_ROUTE_GATE_INTERVALS as u32 + 3 {
            let at = u128::from(sequence) * 2;
            gates.blocked(at, missing);
            gates.active.as_mut().unwrap().discarded[4].observe(sequence);
            gates.end(at + 1, RouteBlockEnd::Recovered);
        }
        gates.blocked(1000, missing);
        gates.active.as_mut().unwrap().discarded[4].observe(101);
        gates.end(1001, RouteBlockEnd::TimedOut);
        assert_eq!(gates.intervals.len(), MAX_ROUTE_GATE_INTERVALS);
        assert_eq!(gates.omitted, 4);
        assert!(gates.intervals.last().unwrap().outcome == RouteBlockEnd::TimedOut);
        assert_eq!(gates.intervals.last().unwrap().end_us, 1001);
        assert_eq!(
            gates.totals[4],
            RouteDiscards {
                count: MAX_ROUTE_GATE_INTERVALS as u64 + 4,
                first_sequence: 0,
                next_sequence: 102,
            }
        );
    }
}
