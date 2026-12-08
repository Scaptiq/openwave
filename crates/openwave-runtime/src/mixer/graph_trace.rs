//! Bounded graph cycle timing, emitted only after the worker stops.
use super::MixerObservation;
use rustix::time::{ClockId, clock_gettime};
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::{Duration, Instant},
};

const RETAINED_CYCLES: usize = 96;

#[derive(Clone, Copy)]
pub(super) enum GraphOutcome {
    Known,
    Unknown,
    Obsolete,
}

impl GraphOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Unknown => "unknown",
            Self::Obsolete => "obsolete",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum GraphFailure {
    Snapshot,
    ServerIdentity,
    Routing,
    Rediscovery,
}

impl GraphFailure {
    fn label(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::ServerIdentity => "server_identity",
            Self::Routing => "routing",
            Self::Rediscovery => "rediscovery",
        }
    }
}

pub(super) struct CycleTiming {
    started: Instant,
    snapshot_finished: Instant,
    reconcile_finished: Option<Instant>,
}

impl CycleTiming {
    pub(super) fn snapshot_finished(started: Instant) -> Self {
        Self {
            started,
            snapshot_finished: Instant::now(),
            reconcile_finished: None,
        }
    }

    pub(super) fn reconciled(&mut self) {
        self.reconcile_finished = Some(Instant::now());
    }

    pub(super) fn prepared(self, observation: &MixerObservation) -> PreparedCycle {
        PreparedCycle {
            timing: self,
            prepared: Instant::now(),
            revision: observation.revision,
            publications: observation.mix_publications.len(),
            issues: observation.errors.len(),
        }
    }
}

pub(super) struct PreparedCycle {
    timing: CycleTiming,
    prepared: Instant,
    revision: u64,
    publications: usize,
    issues: usize,
}

struct CycleRecord {
    ordinal: u64,
    start_monotonic_ns: i128,
    idle_before: Option<Duration>,
    snapshot: Duration,
    reconcile: Option<Duration>,
    prepare: Duration,
    enqueue: Duration,
    elapsed: Duration,
    revision: u64,
    publications: usize,
    issues: usize,
    outcome: GraphOutcome,
    failure: Option<GraphFailure>,
    enqueued: bool,
}

#[derive(Default)]
struct Summary {
    cycles: u64,
    known: u64,
    unknown: u64,
    obsolete: u64,
    max_idle: Duration,
    max_snapshot: Duration,
    max_reconcile: Duration,
    max_prepare: Duration,
    max_enqueue: Duration,
    max_elapsed: Duration,
}

pub(super) struct GraphTrace {
    started: Instant,
    started_monotonic_ns: i128,
    last_publication: Option<Instant>,
    recent: VecDeque<CycleRecord>,
    summary: Summary,
}

impl GraphTrace {
    pub(super) fn from_env() -> Option<Self> {
        if std::env::var("OPENWAVE_WAVECAST_PCM_DIAGNOSTICS").as_deref() != Ok("1") {
            return None;
        }
        // Use the same clock as the PCM trace so the two logs can be joined.
        let before = Instant::now();
        let monotonic = clock_gettime(ClockId::Monotonic);
        Some(Self::new(
            before + before.elapsed() / 2,
            i128::from(monotonic.tv_sec) * 1_000_000_000 + i128::from(monotonic.tv_nsec),
        ))
    }

    fn new(started: Instant, started_monotonic_ns: i128) -> Self {
        Self {
            started,
            started_monotonic_ns,
            last_publication: None,
            recent: VecDeque::with_capacity(RETAINED_CYCLES),
            summary: Summary::default(),
        }
    }

    pub(super) fn record(
        &mut self,
        cycle: PreparedCycle,
        outcome: GraphOutcome,
        failure: Option<GraphFailure>,
        enqueued: bool,
    ) {
        self.record_at(cycle, Instant::now(), outcome, failure, enqueued);
    }

    fn record_at(
        &mut self,
        cycle: PreparedCycle,
        finished: Instant,
        outcome: GraphOutcome,
        failure: Option<GraphFailure>,
        enqueued: bool,
    ) {
        let timing = cycle.timing;
        let summary = &mut self.summary;
        summary.cycles += 1;
        match outcome {
            GraphOutcome::Known => summary.known += 1,
            GraphOutcome::Unknown => summary.unknown += 1,
            GraphOutcome::Obsolete => summary.obsolete += 1,
        }
        let row = CycleRecord {
            ordinal: summary.cycles,
            start_monotonic_ns: self.started_monotonic_ns
                + timing.started.duration_since(self.started).as_nanos() as i128,
            idle_before: self
                .last_publication
                .map(|last| timing.started.duration_since(last)),
            snapshot: timing.snapshot_finished.duration_since(timing.started),
            reconcile: timing
                .reconcile_finished
                .map(|end| end.duration_since(timing.snapshot_finished)),
            prepare: cycle.prepared.duration_since(
                timing
                    .reconcile_finished
                    .unwrap_or(timing.snapshot_finished),
            ),
            enqueue: finished.duration_since(cycle.prepared),
            elapsed: finished.duration_since(timing.started),
            revision: cycle.revision,
            publications: cycle.publications,
            issues: cycle.issues,
            outcome,
            failure,
            enqueued,
        };
        summary.max_idle = summary.max_idle.max(row.idle_before.unwrap_or_default());
        summary.max_snapshot = summary.max_snapshot.max(row.snapshot);
        summary.max_reconcile = summary.max_reconcile.max(row.reconcile.unwrap_or_default());
        summary.max_prepare = summary.max_prepare.max(row.prepare);
        summary.max_enqueue = summary.max_enqueue.max(row.enqueue);
        summary.max_elapsed = summary.max_elapsed.max(row.elapsed);
        self.last_publication = Some(finished);
        if self.recent.len() == RETAINED_CYCLES {
            self.recent.pop_front();
        }
        self.recent.push_back(row);
    }

    pub(super) fn emit(self) {
        if self.summary.cycles > 0 {
            self.write(&mut io::stderr().lock());
        }
    }

    fn write(&self, output: &mut impl Write) {
        for row in &self.recent {
            let idle_before_us = row.idle_before.map(|duration| duration.as_micros());
            let reconcile_us = row.reconcile.map(|duration| duration.as_micros());
            let failure = row.failure.map_or("none", GraphFailure::label);
            let _ = writeln!(
                output,
                "WAVECAST_MIXER_GRAPH_CYCLE ordinal={} start_monotonic_ns={} idle_before_us={idle_before_us:?} snapshot_us={} reconcile_us={reconcile_us:?} prepare_us={} enqueue_us={} elapsed_us={} revision={} outcome={} failure={failure} publications={} issues={} enqueued={}",
                row.ordinal,
                row.start_monotonic_ns,
                row.snapshot.as_micros(),
                row.prepare.as_micros(),
                row.enqueue.as_micros(),
                row.elapsed.as_micros(),
                row.revision,
                row.outcome.label(),
                row.publications,
                row.issues,
                row.enqueued,
            );
        }
        let summary = &self.summary;
        let _ = writeln!(
            output,
            "WAVECAST_MIXER_GRAPH_SUMMARY total_cycles={} retained_cycles={} known={} unknown={} obsolete={} max_idle_before_us={} max_snapshot_us={} max_reconcile_us={} max_prepare_us={} max_enqueue_us={} max_elapsed_us={}",
            summary.cycles,
            self.recent.len(),
            summary.known,
            summary.unknown,
            summary.obsolete,
            summary.max_idle.as_micros(),
            summary.max_snapshot.as_micros(),
            summary.max_reconcile.as_micros(),
            summary.max_prepare.as_micros(),
            summary.max_enqueue.as_micros(),
            summary.max_elapsed.as_micros(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_phases_and_preserves_totals_after_history_rolls_over() {
        let anchor = Instant::now();
        let at = |ms| anchor + Duration::from_millis(ms);
        let mut trace = GraphTrace::new(anchor, 500_000);
        trace.record_at(
            PreparedCycle {
                timing: CycleTiming {
                    started: at(1),
                    snapshot_finished: at(8),
                    reconcile_finished: None,
                },
                prepared: at(9),
                revision: 1,
                publications: 0,
                issues: 1,
            },
            at(10),
            GraphOutcome::Unknown,
            Some(GraphFailure::Snapshot),
            true,
        );
        assert!(trace.recent[0].reconcile.is_none());

        for index in 1..=RETAINED_CYCLES as u64 {
            let start = 10 * index + 2;
            let obsolete = index == 1;
            trace.record_at(
                PreparedCycle {
                    timing: CycleTiming {
                        started: at(start),
                        snapshot_finished: at(start + 1),
                        reconcile_finished: Some(at(start + 3)),
                    },
                    prepared: at(start + 4),
                    revision: 2,
                    publications: usize::from(!obsolete),
                    issues: 0,
                },
                at(start + 5),
                if obsolete {
                    GraphOutcome::Obsolete
                } else {
                    GraphOutcome::Known
                },
                None,
                true,
            );
        }
        assert_eq!(trace.recent.len(), RETAINED_CYCLES);
        let first = &trace.recent[0];
        assert_eq!(first.ordinal, 2);
        assert_eq!(first.start_monotonic_ns, 12_500_000);
        assert_eq!(first.idle_before, Some(Duration::from_millis(2)));
        assert_eq!(first.snapshot, Duration::from_millis(1));
        assert_eq!(first.reconcile, Some(Duration::from_millis(2)));
        assert_eq!(first.prepare, Duration::from_millis(1));
        assert_eq!(first.enqueue, Duration::from_millis(1));
        assert_eq!(first.elapsed, Duration::from_millis(5));
        assert_eq!(trace.summary.known, RETAINED_CYCLES as u64 - 1);
        assert_eq!(trace.summary.unknown, 1);
        assert_eq!(trace.summary.obsolete, 1);
        assert_eq!(trace.summary.max_snapshot, Duration::from_millis(7));
    }
}
