//! Opt-in PCM boundary observations. Keep audio samples and logging I/O out of
//! the stored events and emit bounded evidence after the audio loop exits.
use super::BLOCK_INTERVAL;
use openwave_core::wavecast::{FRAMES_PER_PACKET, MAX_STREAMS, StereoBlock};
use rustix::time::{ClockId, clock_gettime};
use std::{
    io::{self, Write},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const EVENTS_PER_LANE: usize = 8;
const ZERO_THRESHOLD: f32 = 1e-8;
const LOW_PIPE_BYTES: u64 = (2 * FRAMES_PER_PACKET * 2 * size_of::<f32>()) as u64;
const CAPTURE_BOUNDARY: &str = "capture";
const PLAYOUT_BOUNDARY: &str = "playout";

pub(super) struct PcmDiagnostics {
    started: Instant,
    started_monotonic_ns: i128,
    started_unix_us: u128,
    captured: [ZeroRuns; MAX_STREAMS],
    submitted: [ZeroRuns; MAX_STREAMS],
    pipe_events: [usize; MAX_STREAMS],
    events: Vec<Event>,
}

enum Event {
    ZeroRun {
        boundary: &'static str,
        lane: usize,
        gap: Gap,
        terminal: bool,
    },
    PipeLead {
        lane: usize,
        at_us: u128,
        queued_bytes: u64,
        deadline_lag_us: u128,
    },
}

impl PcmDiagnostics {
    pub(super) fn from_env() -> Option<Self> {
        (std::env::var("OPENWAVE_WAVECAST_PCM_DIAGNOSTICS").as_deref() == Ok("1")).then(|| {
            // Match the relative event timestamps to PipeWire's monotonic clock.
            let before = Instant::now();
            let monotonic = clock_gettime(ClockId::Monotonic);
            let started = before + before.elapsed() / 2;
            Self {
                started,
                started_monotonic_ns: i128::from(monotonic.tv_sec) * 1_000_000_000
                    + i128::from(monotonic.tv_nsec),
                started_unix_us: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros(),
                captured: Default::default(),
                submitted: Default::default(),
                pipe_events: [0; MAX_STREAMS],
                events: Vec::with_capacity(3 * MAX_STREAMS * EVENTS_PER_LANE),
            }
        })
    }

    pub(super) fn capture(&mut self, lane: usize, sequence: u32, samples: &StereoBlock) {
        let at_us = self.started.elapsed().as_micros();
        if let Some(gap) = self.captured[lane].observe(samples, Some(sequence), false, at_us) {
            self.events.push(Event::ZeroRun {
                boundary: CAPTURE_BOUNDARY,
                lane,
                gap,
                terminal: false,
            });
        }
    }

    pub(super) fn playback(&mut self, lane: usize, samples: &StereoBlock, receiver_fill: bool) {
        let at_us = self.started.elapsed().as_micros();
        if let Some(gap) = self.submitted[lane].observe(samples, None, receiver_fill, at_us) {
            self.events.push(Event::ZeroRun {
                boundary: PLAYOUT_BOUNDARY,
                lane,
                gap,
                terminal: false,
            });
        }
    }

    pub(super) fn pipe_lead(&mut self, lane: usize, queued_bytes: u64, deadline_lag: Duration) {
        if self.submitted[lane].saw_signal
            && self.pipe_events[lane] < EVENTS_PER_LANE
            && queued_bytes < LOW_PIPE_BYTES
            && deadline_lag >= 2 * BLOCK_INTERVAL
        {
            self.pipe_events[lane] += 1;
            self.events.push(Event::PipeLead {
                lane,
                at_us: self.started.elapsed().as_micros(),
                queued_bytes,
                deadline_lag_us: deadline_lag.as_micros(),
            });
        }
    }
}

impl Drop for PcmDiagnostics {
    fn drop(&mut self) {
        for (boundary, lanes) in [
            (CAPTURE_BOUNDARY, &mut self.captured),
            (PLAYOUT_BOUNDARY, &mut self.submitted),
        ] {
            for (lane, runs) in lanes.iter_mut().enumerate() {
                if let Some(gap) = runs.end_run() {
                    self.events.push(Event::ZeroRun {
                        boundary,
                        lane,
                        gap,
                        terminal: true,
                    });
                }
            }
        }
        let mut output = io::stderr().lock();
        let _ = writeln!(
            output,
            "WAVECAST_PCM_DIAGNOSTICS start_unix_us={} start_monotonic_ns={} events={}",
            self.started_unix_us,
            self.started_monotonic_ns,
            self.events.len()
        );
        for event in &self.events {
            let _ = match event {
                Event::ZeroRun {
                    boundary,
                    lane,
                    gap,
                    terminal,
                } => writeln!(
                    output,
                    "WAVECAST_PCM_ZERO_RUN boundary={boundary} lane={lane} at_us={} first_frame={} frames={} receiver_fill_frames={} capture_sequence={:?} terminal={terminal}",
                    gap.at_us, gap.first_frame, gap.frames, gap.receiver_fill_frames, gap.sequence,
                ),
                Event::PipeLead {
                    lane,
                    at_us,
                    queued_bytes,
                    deadline_lag_us,
                } => writeln!(
                    output,
                    "WAVECAST_PCM_LOW_LEAD lane={lane} at_us={at_us} queued_bytes={queued_bytes} deadline_lag_us={deadline_lag_us}",
                ),
            };
        }
    }
}

#[derive(Default)]
struct ZeroRuns {
    next_frame: u64,
    saw_signal: bool,
    run: Option<Gap>,
    events: usize,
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
        if self.events >= EVENTS_PER_LANE {
            return None;
        }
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
        let gap = self.run.take()?;
        if self.events >= EVENTS_PER_LANE || gap.frames < FRAMES_PER_PACKET as u64 {
            return None;
        }
        self.events += 1;
        Some(gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn includes_terminal_gap_within_the_same_lane_limit() {
        let mut detector = ZeroRuns::default();
        let signal = [[0.25, -0.5]; FRAMES_PER_PACKET];
        let silent = [[0.0; 2]; FRAMES_PER_PACKET];
        assert!(detector.observe(&signal, None, false, 0).is_none());
        for _ in 0..EVENTS_PER_LANE - 1 {
            assert!(detector.observe(&silent, None, false, 10).is_none());
            assert!(detector.observe(&signal, None, false, 20).is_some());
        }
        assert!(detector.observe(&silent, None, true, 30).is_none());
        let terminal = detector.end_run().unwrap();
        assert_eq!(terminal.frames, FRAMES_PER_PACKET as u64);
        assert_eq!(terminal.receiver_fill_frames, terminal.frames);
        assert_eq!(detector.events, EVENTS_PER_LANE);
        assert!(detector.observe(&silent, None, true, 40).is_none());
        assert!(detector.end_run().is_none());
    }
}
