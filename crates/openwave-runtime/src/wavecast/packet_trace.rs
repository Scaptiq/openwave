//! Optional metadata for one lane and a bounded range of packet sequences.
use super::{BLOCK_INTERVAL, DatagramRead, diagnostics::monotonic_anchor};
use openwave_core::wavecast::{Enqueue, MAX_STREAMS};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

const MAX_PACKETS: usize = 8192;
const VARIABLE: &str = "OPENWAVE_WAVECAST_PACKET_TRACE";

#[derive(Debug, PartialEq, Eq)]
struct Selection {
    lane: usize,
    first: u32,
    count: usize,
}

impl Selection {
    fn parse(value: &str) -> Option<Self> {
        let mut parts = value.split(':');
        let lane = parts.next()?.parse().ok()?;
        let first = parts.next()?.parse().ok()?;
        let count = parts.next()?.parse().ok()?;
        (lane < MAX_STREAMS && (1..=MAX_PACKETS).contains(&count) && parts.next().is_none())
            .then_some(Self { lane, first, count })
    }

    fn index(&self, lane: usize, sequence: u32) -> Option<usize> {
        let index = sequence.wrapping_sub(self.first) as usize;
        (lane == self.lane && index < self.count).then_some(index)
    }
}

pub(super) struct PacketTrace {
    selection: Selection,
    started: Instant,
    started_monotonic_ns: i128,
    packets: Box<[PacketRecord]>,
}

#[derive(Default)]
struct PacketRecord {
    captured_us: Option<u64>,
    send: Option<Send>,
    received: Option<Arrival>,
    received_again: Option<Arrival>,
    receive_count: u32,
    concealed: Option<Concealment>,
}

enum Send {
    Offer {
        at_us: u64,
        free_bytes: usize,
        accepted: bool,
    },
    RouteDiscarded(u64),
}

#[derive(Clone, Copy)]
pub(super) enum ReceivePath {
    Timer,
    Async,
}

struct Arrival {
    at_us: u64,
    path: ReceivePath,
    outcome: Enqueue,
    buffered: usize,
}

struct Concealment {
    at_us: u64,
    buffered: usize,
    wake_lag: Duration,
    drain: &'static str,
}

pub(super) struct PacketSample<'a> {
    started: Instant,
    record: &'a mut PacketRecord,
}

impl PacketSample<'_> {
    fn elapsed_us(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    pub(super) fn captured(&mut self) {
        self.record.captured_us = Some(self.elapsed_us());
    }

    pub(super) fn offered(&mut self, free_bytes: usize, accepted: bool) {
        self.record.send = Some(Send::Offer {
            at_us: self.elapsed_us(),
            free_bytes,
            accepted,
        });
    }

    pub(super) fn route_discarded(&mut self) {
        self.record.send = Some(Send::RouteDiscarded(self.elapsed_us()));
    }

    pub(super) fn received(&mut self, path: ReceivePath, outcome: Enqueue, buffered: usize) {
        let arrival = Arrival {
            at_us: self.elapsed_us(),
            path,
            outcome,
            buffered,
        };
        if self.record.received.is_none() {
            self.record.received = Some(arrival);
        } else {
            self.record.received_again = Some(arrival);
        }
        self.record.receive_count = self.record.receive_count.saturating_add(1);
    }

    pub(super) fn concealed(&mut self, buffered: usize, wake_lag: Duration, drain: &DatagramRead) {
        let drain = match drain {
            DatagramRead::Idle if wake_lag < 2 * BLOCK_INTERVAL => "skipped",
            DatagramRead::Idle => "empty",
            DatagramRead::Packet => "budget",
            DatagramRead::PeerClosed => unreachable!("peer close ends playout"),
        };
        let decision = Concealment {
            at_us: self.elapsed_us(),
            buffered,
            wake_lag,
            drain,
        };
        self.record.concealed.get_or_insert(decision);
    }
}

impl PacketTrace {
    pub(super) fn from_env() -> Option<Self> {
        let value = std::env::var_os(VARIABLE)?;
        let Some(selection) = value.to_str().and_then(Selection::parse) else {
            log::warn!("Invalid {VARIABLE}; expected lane:first_sequence:count with count 1–8192");
            return None;
        };
        Some(Self::new(selection))
    }

    fn new(selection: Selection) -> Self {
        let (started, started_monotonic_ns) = monotonic_anchor();
        let packets = std::iter::repeat_with(PacketRecord::default)
            .take(selection.count)
            .collect();
        Self {
            selection,
            started,
            started_monotonic_ns,
            packets,
        }
    }

    pub(super) fn traces_lane(&self, lane: usize) -> bool {
        lane == self.selection.lane
    }

    pub(super) fn packet(&mut self, lane: usize, sequence: u32) -> Option<PacketSample<'_>> {
        let index = self.selection.index(lane, sequence)?;
        Some(PacketSample {
            started: self.started,
            record: &mut self.packets[index],
        })
    }

    fn emit(&self, output: &mut impl Write) -> io::Result<()> {
        let Selection { lane, first, count } = self.selection;
        writeln!(
            output,
            "WAVECAST_PCM_PACKET_TRACE lane={lane} first_sequence={first} count={count} start_monotonic_ns={}",
            self.started_monotonic_ns
        )?;
        for (index, record) in self.packets.iter().enumerate() {
            let sequence = first.wrapping_add(index as u32);
            let prefix = format_args!("WAVECAST_PCM_PACKET lane={lane} sequence={sequence}");
            if let Some(at_us) = record.captured_us {
                writeln!(output, "{prefix} event=captured at_us={at_us}")?;
            }
            match record.send {
                Some(Send::Offer {
                    at_us,
                    free_bytes,
                    accepted,
                }) => {
                    let event = if accepted { "offered" } else { "offer_failed" };
                    writeln!(
                        output,
                        "{prefix} event={event} at_us={at_us} free_bytes={free_bytes}"
                    )?;
                }
                Some(Send::RouteDiscarded(at_us)) => {
                    writeln!(output, "{prefix} event=route_discarded at_us={at_us}")?;
                }
                None => {}
            }
            if let Some(arrival) = &record.received {
                arrival.emit(output, prefix, "received", record.receive_count)?;
            }
            if let Some(arrival) = &record.received_again {
                arrival.emit(output, prefix, "received_again", record.receive_count)?;
            }
            if let Some(event) = &record.concealed {
                writeln!(
                    output,
                    "{prefix} event=concealed at_us={} buffered={} wake_lag_us={} drain={}",
                    event.at_us,
                    event.buffered,
                    event.wake_lag.as_micros(),
                    event.drain,
                )?;
            }
        }
        Ok(())
    }
}

impl Arrival {
    fn emit(
        &self,
        output: &mut impl Write,
        prefix: std::fmt::Arguments<'_>,
        event: &str,
        receive_count: u32,
    ) -> io::Result<()> {
        let path = match self.path {
            ReceivePath::Timer => "timer",
            ReceivePath::Async => "async",
        };
        let outcome = match self.outcome {
            Enqueue::Queued => "queued",
            Enqueue::Late => "late",
            Enqueue::Duplicate => "duplicate",
            Enqueue::TooFarAhead => "too_far_ahead",
        };
        writeln!(
            output,
            "{prefix} event={event} at_us={} path={path} outcome={outcome} buffered={} count={receive_count}",
            self.at_us, self.buffered,
        )
    }
}

impl Drop for PacketTrace {
    fn drop(&mut self) {
        let _ = self.emit(&mut io::stderr().lock());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_selection_is_bounded_and_matches_wrapped_sequences_only_on_the_selected_lane() {
        for value in ["4:0:8193", "5:0:1", "4:0:0", "4:0:1:x", "4:-1:1", "4:1"] {
            assert!(Selection::parse(value).is_none());
        }
        let selection = Selection::parse("4:4294967295:2").unwrap();
        assert_eq!(selection.index(4, u32::MAX), Some(0));
        assert_eq!(selection.index(4, 0), Some(1));
        assert_eq!(selection.index(4, 1), None);
        assert_eq!(selection.index(3, 0), None);
    }

    #[test]
    fn trace_keeps_capture_offer_and_concealment_with_first_and_last_arrival() {
        let mut trace = PacketTrace::new(Selection::parse("4:4302:2").unwrap());
        let mut record = trace.packet(4, 4302).unwrap();
        record.captured();
        record.offered(911, true);
        record.concealed(0, Duration::ZERO, &DatagramRead::Idle);
        record.received(ReceivePath::Async, Enqueue::Late, 3);
        record.received(ReceivePath::Timer, Enqueue::Late, 4);
        record.received(ReceivePath::Async, Enqueue::Late, 7);
        trace.packet(4, 4303).unwrap().route_discarded();

        let mut log = Vec::new();
        trace.emit(&mut log).unwrap();
        let log = String::from_utf8(log).unwrap();
        assert!(log.contains("sequence=4302 event=captured"));
        assert!(log.contains("sequence=4302 event=offered"));
        assert!(log.contains("free_bytes=911"));
        assert!(log.contains("sequence=4302 event=concealed"));
        assert!(log.contains("wake_lag_us=0 drain=skipped"));
        assert!(log.contains("outcome=late buffered=3 count=3"));
        assert!(log.contains("sequence=4302 event=received_again"));
        assert!(log.contains("outcome=late buffered=7 count=3"));
        assert!(log.contains("sequence=4303 event=route_discarded"));
        assert!(!log.contains("buffered=4"));
    }
}
