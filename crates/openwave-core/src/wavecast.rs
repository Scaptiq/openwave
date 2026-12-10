//! Framing and playout for the OpenWave-to-OpenWave audio transport.
//!
//! The authenticated connection binds stream slots for its lifetime. Each
//! slot has an independent, wrapping packet sequence. Only the media itself
//! travels in datagrams. Connection and routing control live in the worker.

use thiserror::Error;

pub const MAX_STREAMS: usize = 5;
pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAMES_PER_PACKET: usize = 120;
pub const PRE_ROLL_PACKETS: usize = 8;
pub const RECEIVE_WINDOW_PACKETS: usize = 32;

const HEADER_BYTES: usize = 12;
const MAGIC: [u8; 4] = *b"OWC1";
const RECOVERY_HISTORY_BLOCKS: u32 = u16::BITS;
const REBUFFER_LATE_MISSES: u32 = 3;
const REBUFFER_LOW_WATER_PACKETS: usize = 2;
const REBUFFER_AHEAD_PACKETS: u8 = 3;
/// Playout ticks (120 frames each) observed before judging standing latency: 1 s.
const TRIM_WINDOW_TICKS: u16 = 400;
/// Queue depth that the lane keeps even at the shallowest point of a window.
const TRIM_TARGET_PACKETS: usize = PRE_ROLL_PACKETS;
/// Excess below this is left alone, so jitter does not cause frequent trims.
const TRIM_MIN_EXCESS_PACKETS: usize = 4;
const _: () = assert!(RECEIVE_WINDOW_PACKETS.is_power_of_two());

pub const DATAGRAM_BYTES: usize = HEADER_BYTES + FRAMES_PER_PACKET * 2 * size_of::<f32>();
pub type StereoBlock = [[f32; 2]; FRAMES_PER_PACKET];

#[derive(Clone, Debug, PartialEq)]
pub struct MediaPacket {
    pub stream: u8,
    pub sequence: u32,
    pub samples: StereoBlock,
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum PacketError {
    #[error("invalid Wave Cast datagram length {0}")]
    InvalidLength(usize),
    #[error("unsupported Wave Cast media header")]
    InvalidHeader,
    #[error("invalid Wave Cast stream slot {0}")]
    InvalidStream(u8),
    #[error("Wave Cast media contains a nonfinite sample")]
    NonFinite,
}

fn index(stream: u8) -> Result<usize, PacketError> {
    let index = usize::from(stream);
    if index < MAX_STREAMS {
        Ok(index)
    } else {
        Err(PacketError::InvalidStream(stream))
    }
}

fn validate_samples(samples: &StereoBlock) -> Result<(), PacketError> {
    if samples.iter().flatten().all(|sample| sample.is_finite()) {
        Ok(())
    } else {
        Err(PacketError::NonFinite)
    }
}

impl MediaPacket {
    /// Header: version magic, stream slot, three zero bytes, BE sequence.
    /// Body: exactly 120 stereo frames of interleaved little-endian f32 PCM.
    pub fn encode(&self) -> Result<[u8; DATAGRAM_BYTES], PacketError> {
        index(self.stream)?;
        validate_samples(&self.samples)?;
        let mut output = [0; DATAGRAM_BYTES];
        output[..4].copy_from_slice(&MAGIC);
        output[4] = self.stream;
        output[8..HEADER_BYTES].copy_from_slice(&self.sequence.to_be_bytes());
        for (destination, sample) in output[HEADER_BYTES..]
            .chunks_exact_mut(size_of::<f32>())
            .zip(self.samples.iter().flatten())
        {
            destination.copy_from_slice(&sample.to_le_bytes());
        }
        Ok(output)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() != DATAGRAM_BYTES {
            return Err(PacketError::InvalidLength(bytes.len()));
        }
        if bytes[..4] != MAGIC || bytes[5..8] != [0; 3] {
            return Err(PacketError::InvalidHeader);
        }
        let stream = bytes[4];
        index(stream)?;
        let sequence = u32::from_be_bytes(bytes[8..HEADER_BYTES].try_into().unwrap());
        let mut samples = [[0.0; 2]; FRAMES_PER_PACKET];
        for (sample, source) in samples
            .iter_mut()
            .flatten()
            .zip(bytes[HEADER_BYTES..].chunks_exact(size_of::<f32>()))
        {
            *sample = f32::from_le_bytes(source.try_into().unwrap());
            if !sample.is_finite() {
                return Err(PacketError::NonFinite);
            }
        }
        Ok(Self {
            stream,
            sequence,
            samples,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueue {
    Queued,
    Duplicate,
    Late,
    TooFarAhead,
}

/// Waiting, Rebuffering and Concealed request silence. Only Concealed retires
/// a missing packet. Nothing allocates in encode, decode or playout.
#[derive(Debug, PartialEq)]
#[allow(clippy::large_enum_variant)] // Inline samples keep playout allocation-free.
pub enum Playout {
    Audio(StereoBlock),
    Waiting,
    Concealed,
    Rebuffering,
}

struct Slot {
    sequence: u32,
    samples: StereoBlock,
}

struct PreRoll {
    first: u32,
    ticks: usize,
    report_rebuffer: bool,
}

struct AheadRun {
    cursor: u32,
    last_sequence: u32,
    count: u8,
}

struct Lane {
    slots: Box<[Option<Slot>]>,
    queued: usize,
    next: Option<u32>,
    retired: Option<u32>,
    last_audio: Option<u32>,
    pre_roll: Option<PreRoll>,
    consecutive_losses: usize,
    recent_misses: u16,
    late_misses: u16,
    ahead_run: Option<AheadRun>,
    depth_floor: usize,
    depth_ticks: u16,
    trimmed: u64,
}

fn distance(sequence: u32, origin: u32) -> i32 {
    sequence.wrapping_sub(origin) as i32
}

fn slot(sequence: u32) -> usize {
    sequence as usize & (RECEIVE_WINDOW_PACKETS - 1)
}

impl Lane {
    fn new() -> Self {
        Self {
            slots: std::iter::repeat_with(|| None)
                .take(RECEIVE_WINDOW_PACKETS)
                .collect(),
            queued: 0,
            next: None,
            retired: None,
            last_audio: None,
            pre_roll: None,
            consecutive_losses: 0,
            recent_misses: 0,
            late_misses: 0,
            ahead_run: None,
            depth_floor: usize::MAX,
            depth_ticks: 0,
            trimmed: 0,
        }
    }

    fn reset(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
        self.queued = 0;
        self.next = None;
        self.retired = None;
        self.last_audio = None;
        self.pre_roll = None;
        self.consecutive_losses = 0;
        self.recent_misses = 0;
        self.late_misses = 0;
        self.ahead_run = None;
        self.reset_depth_window();
    }

    fn reset_depth_window(&mut self) {
        self.depth_floor = usize::MAX;
        self.depth_ticks = 0;
    }

    /// Sender and receiver run at the same rate, so latency gained while the
    /// playback pipe starts or after a stall never drains by itself. A deep
    /// standing queue leaves no room for the next burst, and the window then
    /// rejects new packets that later play as silence. When even the
    /// shallowest point of a full window keeps excess packets, discard that
    /// excess from the oldest end once.
    fn trim_standing_latency(&mut self) {
        self.depth_floor = self.depth_floor.min(self.queued);
        self.depth_ticks += 1;
        if self.depth_ticks < TRIM_WINDOW_TICKS {
            return;
        }
        let excess = self.depth_floor.saturating_sub(TRIM_TARGET_PACKETS);
        self.reset_depth_window();
        if excess < TRIM_MIN_EXCESS_PACKETS {
            return;
        }
        let Some(mut next) = self.next else {
            return;
        };
        let mut discarded = 0;
        while discarded < excess {
            if self.slots[slot(next)].take().is_some() {
                self.queued -= 1;
                discarded += 1;
            }
            self.retired = Some(next);
            next = next.wrapping_add(1);
        }
        self.next = Some(next);
        self.recent_misses = 0;
        self.late_misses = 0;
        self.ahead_run = None;
        self.trimmed += discarded as u64;
    }

    fn enqueue(&mut self, packet: MediaPacket) -> Enqueue {
        let sequence = packet.sequence;
        if let Some(retired) = self.retired
            && distance(sequence, retired) <= 0
        {
            let age = distance(sequence, retired).unsigned_abs();
            if age < RECOVERY_HISTORY_BLOCKS {
                // Associate a late arrival with the specific missed slot.
                // Repeated arrivals and already played packets do not count.
                self.late_misses |= self.recent_misses & (1 << age);
            }
            return Enqueue::Late;
        }
        match self.next {
            None => {
                self.next = Some(sequence);
                self.pre_roll = Some(PreRoll {
                    first: sequence,
                    ticks: 0,
                    report_rebuffer: false,
                });
            }
            Some(next) => match distance(sequence, next) {
                i32::MIN => return Enqueue::TooFarAhead,
                behind if behind < 0 => {
                    if !self.pre_roll.as_ref().is_some_and(|warmup| {
                        distance(sequence, warmup.first) >= -(PRE_ROLL_PACKETS as i32)
                    }) {
                        return Enqueue::Late;
                    }
                    self.next = Some(sequence);
                    // Rewind is limited to startup. Drop the tail of the old
                    // window so ring entries never alias valid sequences.
                    for entry in &mut self.slots {
                        if entry.as_ref().is_some_and(|entry| {
                            entry.sequence.wrapping_sub(sequence) >= RECEIVE_WINDOW_PACKETS as u32
                        }) {
                            *entry = None;
                            self.queued -= 1;
                        }
                    }
                }
                ahead if ahead as usize >= RECEIVE_WINDOW_PACKETS => {
                    if ahead as usize == RECEIVE_WINDOW_PACKETS
                        && self.last_audio.is_none()
                        && self.queued == RECEIVE_WINDOW_PACKETS
                        && let Some(warmup) = &mut self.pre_roll
                    {
                        // Keep a contiguous window of the newest audio while
                        // the playback pipe is starting.
                        let oldest = self.slots[slot(next)].take();
                        debug_assert!(oldest.is_some_and(|item| item.sequence == next));
                        self.queued -= 1;
                        self.retired = Some(next);
                        warmup.first = next.wrapping_add(1);
                        self.next = Some(warmup.first);
                    } else {
                        if !self.repeated_near_overflow(sequence, next, ahead) {
                            return Enqueue::TooFarAhead;
                        }
                        // The lane's playout cursor can fall an entire receive
                        // window behind. Continuing to discard its newest packets
                        // would leave recurring holes in the next window as well.
                        self.slots.iter_mut().for_each(|slot| *slot = None);
                        self.queued = 0;
                        self.next = Some(sequence);
                        self.retired = Some(sequence.wrapping_sub(1));
                        self.start_rebuffer(sequence, true);
                    }
                }
                _ => {}
            },
        }

        let entry = &mut self.slots[slot(sequence)];
        if let Some(item) = entry {
            debug_assert_eq!(item.sequence, sequence);
            return Enqueue::Duplicate;
        }
        *entry = Some(Slot {
            sequence,
            samples: packet.samples,
        });
        self.queued += 1;
        Enqueue::Queued
    }

    fn repeated_near_overflow(&mut self, sequence: u32, next: u32, ahead: i32) -> bool {
        let edge = RECEIVE_WINDOW_PACKETS as i32;
        if self.pre_roll.is_some()
            || self.queued < PRE_ROLL_PACKETS
            || !(edge..edge + PRE_ROLL_PACKETS as i32).contains(&ahead)
        {
            return false;
        }
        match &mut self.ahead_run {
            Some(run) if distance(next, run.cursor) < RECOVERY_HISTORY_BLOCKS as i32 => {
                if distance(sequence, run.last_sequence) > 0 {
                    run.last_sequence = sequence;
                    run.count += 1;
                }
                run.count >= REBUFFER_AHEAD_PACKETS
            }
            run => {
                *run = Some(AheadRun {
                    cursor: next,
                    last_sequence: sequence,
                    count: 1,
                });
                false
            }
        }
    }

    fn start_rebuffer(&mut self, next: u32, report_on_next_output: bool) {
        self.pre_roll = Some(PreRoll {
            first: next,
            ticks: usize::from(!report_on_next_output),
            report_rebuffer: report_on_next_output,
        });
        self.consecutive_losses = 0;
        self.recent_misses = 0;
        self.late_misses = 0;
        self.ahead_run = None;
        self.reset_depth_window();
    }

    fn playout(&mut self) -> Playout {
        let Some(next) = self.next else {
            return Playout::Waiting;
        };
        if let Some(warmup) = &mut self.pre_roll {
            if std::mem::take(&mut warmup.report_rebuffer) {
                warmup.ticks = 1;
                return Playout::Rebuffering;
            }
            // A local FIFO refill can request several blocks in a single
            // wakeup. Allow time for a packet lead and bound the wait even if
            // only a few packets survive at startup.
            if warmup.ticks < PRE_ROLL_PACKETS
                || (self.queued < PRE_ROLL_PACKETS && warmup.ticks < RECEIVE_WINDOW_PACKETS)
            {
                warmup.ticks += 1;
                return Playout::Waiting;
            }
            self.pre_roll = None;
        }
        if self.queued <= REBUFFER_LOW_WATER_PACKETS
            && self.late_misses.count_ones() >= REBUFFER_LATE_MISSES
        {
            // Hold the next unplayed sequence while packets fill the lane.
            // This output is the first block of the bounded pre-roll.
            self.start_rebuffer(next, false);
            return Playout::Rebuffering;
        }
        self.trim_standing_latency();
        let Some(next) = self.next else {
            return Playout::Waiting;
        };
        self.next = Some(next.wrapping_add(1));
        self.retired = Some(next);
        self.recent_misses <<= 1;
        self.late_misses <<= 1;
        if let Some(item) = self.slots[slot(next)].take() {
            debug_assert_eq!(item.sequence, next);
            self.queued -= 1;
            self.consecutive_losses = 0;
            self.last_audio = Some(next);
            return Playout::Audio(item.samples);
        }
        self.recent_misses |= 1;
        self.consecutive_losses += 1;
        if self.consecutive_losses >= RECEIVE_WINDOW_PACKETS && self.queued == 0 {
            // A stopped sender can resume immediately after its last real
            // audio packet. Forget the speculative sequence steps in silence.
            self.next = None;
            self.retired = self.last_audio;
            self.consecutive_losses = 0;
            self.recent_misses = 0;
            self.late_misses = 0;
            self.ahead_run = None;
        }
        Playout::Concealed
    }
}

/// Five bounded playout lanes. Call `playout` once per output block
/// of 120 frames needed by each active output. Pre-roll uses output demand and
/// queued network packets to avoid starting with an empty jitter buffer.
pub struct Receiver {
    lanes: [Lane; MAX_STREAMS],
}

impl Receiver {
    pub fn new() -> Self {
        Self {
            lanes: std::array::from_fn(|_| Lane::new()),
        }
    }

    pub fn enqueue(&mut self, packet: MediaPacket) -> Result<Enqueue, PacketError> {
        let stream = index(packet.stream)?;
        validate_samples(&packet.samples)?;
        Ok(self.lanes[stream].enqueue(packet))
    }

    pub fn playout(&mut self, stream: u8) -> Result<Playout, PacketError> {
        Ok(self.lanes[index(stream)?].playout())
    }

    /// Number of packets currently waiting in the lane's reorder window.
    pub fn buffered_packets(&self, stream: u8) -> Result<usize, PacketError> {
        Ok(self.lanes[index(stream)?].queued)
    }

    /// Expected sequence and queued packet count before the next playout call.
    pub fn playout_position(&self, stream: u8) -> Result<(Option<u32>, usize), PacketError> {
        let lane = &self.lanes[index(stream)?];
        Ok((lane.next, lane.queued))
    }

    /// Packets discarded from the oldest end to remove standing latency.
    pub fn trimmed_packets(&self, stream: u8) -> Result<u64, PacketError> {
        Ok(self.lanes[index(stream)?].trimmed)
    }

    pub fn reset(&mut self, stream: u8) -> Result<(), PacketError> {
        self.lanes[index(stream)?].reset();
        Ok(())
    }
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(stream: u8, sequence: u32, value: f32) -> MediaPacket {
        MediaPacket {
            stream,
            sequence,
            samples: [[value, -value]; FRAMES_PER_PACKET],
        }
    }

    fn wait_through_sparse_startup(receiver: &mut Receiver, stream: u8) {
        for _ in 0..RECEIVE_WINDOW_PACKETS {
            assert_eq!(receiver.playout(stream), Ok(Playout::Waiting));
        }
    }

    fn play_initial_lead(receiver: &mut Receiver, first: u32) -> u32 {
        for offset in 0..PRE_ROLL_PACKETS as u32 {
            let sequence = first.wrapping_add(offset);
            assert_eq!(
                receiver.enqueue(packet(0, sequence, 0.125)),
                Ok(Enqueue::Queued)
            );
        }
        for _ in 0..PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        for _ in 0..PRE_ROLL_PACKETS {
            assert_eq!(
                receiver.playout(0),
                Ok(Playout::Audio([[0.125, -0.125]; FRAMES_PER_PACKET]))
            );
        }
        first.wrapping_add(PRE_ROLL_PACKETS as u32)
    }

    fn audio(sequence: u32) -> Playout {
        let value = sequence as f32;
        Playout::Audio([[value, -value]; FRAMES_PER_PACKET])
    }

    /// Start a lane with `depth` packets queued after its initial pre-roll.
    fn start_with_depth(receiver: &mut Receiver, depth: u32) -> (u32, u32) {
        for sequence in 0..depth {
            receiver
                .enqueue(packet(0, sequence, sequence as f32))
                .unwrap();
        }
        for _ in 0..PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        (0, depth)
    }

    #[test]
    fn standing_latency_is_trimmed_once_from_the_oldest_end() {
        let mut receiver = Receiver::new();
        let depth = 20;
        let (mut played, mut sent) = start_with_depth(&mut receiver, depth);
        // Steady state: one packet arrives per playout, so the depth never drains.
        for _ in 1..TRIM_WINDOW_TICKS {
            assert_eq!(receiver.playout(0), Ok(audio(played)));
            played += 1;
            receiver.enqueue(packet(0, sent, sent as f32)).unwrap();
            sent += 1;
        }
        assert_eq!(receiver.trimmed_packets(0), Ok(0));
        // The window closes on this playout: twelve excess packets are skipped.
        let excess = depth - TRIM_TARGET_PACKETS as u32;
        assert_eq!(receiver.playout(0), Ok(audio(played + excess)));
        assert_eq!(receiver.trimmed_packets(0), Ok(u64::from(excess)));
        assert_eq!(receiver.buffered_packets(0), Ok(TRIM_TARGET_PACKETS - 1));
        // Older packets now arrive late instead of replaying.
        assert_eq!(receiver.enqueue(packet(0, played, 0.0)), Ok(Enqueue::Late));
        played += excess + 1;
        for _ in 0..TRIM_WINDOW_TICKS {
            receiver.enqueue(packet(0, sent, sent as f32)).unwrap();
            sent += 1;
            assert_eq!(receiver.playout(0), Ok(audio(played)));
            played += 1;
        }
        assert_eq!(receiver.trimmed_packets(0), Ok(u64::from(excess)));
    }

    #[test]
    fn a_single_shallow_point_in_the_window_prevents_a_trim() {
        let mut receiver = Receiver::new();
        let (mut played, mut sent) = start_with_depth(&mut receiver, 20);
        for tick in 0..TRIM_WINDOW_TICKS * 2 {
            assert_eq!(receiver.playout(0), Ok(audio(played)));
            played += 1;
            // Once per window the queue dips to the target plus a small margin,
            // as after a sender stall, and the burst then refills it.
            let arrivals = match tick % TRIM_WINDOW_TICKS {
                100..=109 => 0,
                110 => 11,
                _ => 1,
            };
            for _ in 0..arrivals {
                receiver.enqueue(packet(0, sent, sent as f32)).unwrap();
                sent += 1;
            }
        }
        assert_eq!(receiver.trimmed_packets(0), Ok(0));
    }

    #[test]
    fn recurring_late_misses_restore_lead_without_replaying_retired_packets() {
        let mut receiver = Receiver::new();
        let mut next = play_initial_lead(&mut receiver, u32::MAX - PRE_ROLL_PACKETS as u32 - 1);
        for miss in 0..REBUFFER_LATE_MISSES {
            let late = packet(0, next, 0.2);
            assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
            next = next.wrapping_add(1);
            if miss + 1 < REBUFFER_LATE_MISSES {
                let ready = packet(0, next, 0.3);
                assert_eq!(receiver.enqueue(ready.clone()), Ok(Enqueue::Queued));
                assert_eq!(receiver.playout(0), Ok(Playout::Audio(ready.samples)));
                next = next.wrapping_add(1);
            }
            assert_eq!(receiver.enqueue(late), Ok(Enqueue::Late));
        }

        let first = packet(0, next, 0.4);
        assert_eq!(receiver.enqueue(first.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.playout(0), Ok(Playout::Rebuffering));
        for _ in 1..PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        assert_eq!(receiver.buffered_packets(0), Ok(1));
        assert_eq!(
            receiver.enqueue(packet(0, next.wrapping_sub(1), 0.2)),
            Ok(Enqueue::Late)
        );
        for offset in 1..PRE_ROLL_PACKETS as u32 {
            assert_eq!(
                receiver.enqueue(packet(0, next.wrapping_add(offset), 0.5)),
                Ok(Enqueue::Queued)
            );
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(first.samples)));

        // Once the original cadence resumes, the new lead keeps later blocks
        // in order without recurring silence or an ever-growing backlog.
        for offset in 1..(RECEIVE_WINDOW_PACKETS as u32 * 2) {
            let incoming = next.wrapping_add(PRE_ROLL_PACKETS as u32 + offset - 1);
            assert_eq!(
                receiver.enqueue(packet(0, incoming, 0.5)),
                Ok(Enqueue::Queued)
            );
            assert_eq!(
                receiver.playout(0),
                Ok(Playout::Audio([[0.5, -0.5]; FRAMES_PER_PACKET]))
            );
        }
        assert_eq!(receiver.buffered_packets(0), Ok(PRE_ROLL_PACKETS - 1));
    }

    #[test]
    fn missing_packets_and_repeated_late_copies_do_not_force_rebuffering() {
        let mut receiver = Receiver::new();
        let first_miss = play_initial_lead(&mut receiver, 0);
        let mut next = first_miss;
        for _ in 0..REBUFFER_LATE_MISSES + 1 {
            assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
            next += 1;
            // Only the first missing sequence ever arrives late. Copies of it
            // and of already played audio cannot turn the other losses late.
            assert_eq!(
                receiver.enqueue(packet(0, first_miss, 0.2)),
                Ok(Enqueue::Late)
            );
            assert_eq!(
                receiver.enqueue(packet(0, next - 2, 0.2)),
                Ok(Enqueue::Late)
            );
            let ready = packet(0, next, 0.3);
            assert_eq!(receiver.enqueue(ready.clone()), Ok(Enqueue::Queued));
            assert_eq!(receiver.playout(0), Ok(Playout::Audio(ready.samples)));
            next += 1;
        }
    }

    #[test]
    fn full_startup_window_keeps_the_latest_contiguous_audio() {
        let mut receiver = Receiver::new();
        let window = RECEIVE_WINDOW_PACKETS as u32;
        let start = u32::MAX - window / 2;
        let block = |offset| {
            packet(
                0,
                start.wrapping_add(offset),
                (offset + 1) as f32 / (2 * window) as f32,
            )
        };
        for offset in 0..window {
            assert_eq!(receiver.enqueue(block(offset)), Ok(Enqueue::Queued));
        }
        for ahead in [window + 1, window + 1000] {
            assert_eq!(receiver.enqueue(block(ahead)), Ok(Enqueue::TooFarAhead));
        }
        for offset in window..2 * window {
            assert_eq!(receiver.enqueue(block(offset)), Ok(Enqueue::Queued));
            assert_eq!(receiver.buffered_packets(0), Ok(RECEIVE_WINDOW_PACKETS));
        }
        assert_eq!(receiver.enqueue(block(window - 1)), Ok(Enqueue::Late));
        assert_eq!(receiver.enqueue(block(window)), Ok(Enqueue::Duplicate));
        for _ in 0..PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        for offset in window..2 * window {
            assert_eq!(
                receiver.playout(0),
                Ok(Playout::Audio(block(offset).samples))
            );
        }
    }

    #[test]
    fn recurring_near_overflow_reanchors_at_fresh_audio_instead_of_dropping_forever() {
        let mut receiver = Receiver::new();
        let start = u32::MAX - RECEIVE_WINDOW_PACKETS as u32 - 1;
        for offset in 0..RECEIVE_WINDOW_PACKETS as u32 {
            let sequence = start.wrapping_add(offset);
            assert_eq!(
                receiver.enqueue(packet(0, sequence, 0.125)),
                Ok(Enqueue::Queued)
            );
        }
        for _ in 0..PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        assert_eq!(
            receiver.playout(0),
            Ok(Playout::Audio([[0.125, -0.125]; FRAMES_PER_PACKET]))
        );
        let edge = start.wrapping_add(RECEIVE_WINDOW_PACKETS as u32 + 1);
        for offset in 0..3 {
            assert_eq!(
                receiver.enqueue(packet(0, edge.wrapping_add(1000 + offset), 0.2)),
                Ok(Enqueue::TooFarAhead)
            );
        }
        for _ in 0..3 {
            assert_eq!(
                receiver.enqueue(packet(0, edge, 0.2)),
                Ok(Enqueue::TooFarAhead)
            );
        }
        assert_eq!(receiver.buffered_packets(0), Ok(RECEIVE_WINDOW_PACKETS - 1));
        assert_eq!(
            receiver.playout(0),
            Ok(Playout::Audio([[0.125, -0.125]; FRAMES_PER_PACKET]))
        );
        assert_eq!(
            receiver.enqueue(packet(0, edge.wrapping_add(1), 0.3)),
            Ok(Enqueue::TooFarAhead)
        );
        let fresh = packet(0, edge.wrapping_add(2), 0.5);
        assert_eq!(receiver.enqueue(fresh.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.buffered_packets(0), Ok(1));
        assert_eq!(
            receiver.enqueue(packet(0, edge.wrapping_add(1), 0.3)),
            Ok(Enqueue::Late)
        );
        assert_eq!(receiver.playout(0), Ok(Playout::Rebuffering));

        for offset in 1..PRE_ROLL_PACKETS as u32 {
            assert_eq!(
                receiver.enqueue(packet(0, fresh.sequence.wrapping_add(offset), 0.625)),
                Ok(Enqueue::Queued)
            );
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(fresh.samples)));
        for offset in 0..(RECEIVE_WINDOW_PACKETS as u32 * 2) {
            let incoming = fresh
                .sequence
                .wrapping_add(PRE_ROLL_PACKETS as u32 + offset);
            assert_eq!(
                receiver.enqueue(packet(0, incoming, 0.625)),
                Ok(Enqueue::Queued)
            );
            assert_eq!(
                receiver.playout(0),
                Ok(Playout::Audio([[0.625, -0.625]; FRAMES_PER_PACKET]))
            );
        }
        assert_eq!(receiver.buffered_packets(0), Ok(PRE_ROLL_PACKETS - 1));
    }

    #[test]
    fn a_stalled_sender_can_resume_with_its_next_new_sequence() {
        let mut receiver = Receiver::new();
        let next = play_initial_lead(&mut receiver, u32::MAX - PRE_ROLL_PACKETS as u32 + 1);
        assert_eq!(next, 0);
        for _ in 0..RECEIVE_WINDOW_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        assert_eq!(
            receiver.enqueue(packet(0, u32::MAX, 0.2)),
            Ok(Enqueue::Late)
        );
        let resumed = packet(0, next, 0.45);
        assert_eq!(receiver.enqueue(resumed.clone()), Ok(Enqueue::Queued));
        wait_through_sparse_startup(&mut receiver, 0);
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(resumed.samples)));
    }

    #[test]
    fn startup_waits_for_packet_depth_after_a_burst_of_output_requests() {
        let mut receiver = Receiver::new();
        let first = packet(0, 0, 0.125);
        assert_eq!(receiver.enqueue(first.clone()), Ok(Enqueue::Queued));
        for _ in 0..=PRE_ROLL_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        }
        for sequence in 1..PRE_ROLL_PACKETS as u32 {
            assert_eq!(
                receiver.enqueue(packet(0, sequence, 0.5)),
                Ok(Enqueue::Queued)
            );
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(first.samples)));
    }

    #[test]
    fn wire_format_is_fixed_and_rejects_bad_headers_and_samples() {
        let packet = packet(4, 17, 0.125);
        let bytes = packet.encode().unwrap();
        assert_eq!(
            &bytes[..HEADER_BYTES],
            b"OWC1\x04\x00\x00\x00\x00\x00\x00\x11"
        );
        assert_eq!(bytes.len(), 972);
        assert_eq!(&bytes[12..16], &0.125_f32.to_le_bytes());
        assert_eq!(&bytes[16..20], &(-0.125_f32).to_le_bytes());
        assert_eq!(MediaPacket::decode(&bytes), Ok(packet));
        assert_eq!(
            MediaPacket::decode(&bytes[..HEADER_BYTES]),
            Err(PacketError::InvalidLength(HEADER_BYTES))
        );
        let mut wrong_slot = bytes;
        wrong_slot[4] = 5;
        assert_eq!(
            MediaPacket::decode(&wrong_slot),
            Err(PacketError::InvalidStream(5))
        );
        let mut reserved = bytes;
        reserved[7] = 1;
        assert_eq!(
            MediaPacket::decode(&reserved),
            Err(PacketError::InvalidHeader)
        );
        let mut infinite = bytes;
        infinite[12..16].copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert_eq!(MediaPacket::decode(&infinite), Err(PacketError::NonFinite));
    }

    #[test]
    fn startup_reordering_wrap_duplicates_and_loss_preserve_audio_order() {
        let mut receiver = Receiver::new();
        let first = packet(0, u32::MAX, 0.25);
        let second = packet(0, 0, 0.5);
        let fourth = packet(0, 2, 0.75);
        assert_eq!(receiver.enqueue(second.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(fourth.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(first.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(second.clone()), Ok(Enqueue::Duplicate));
        wait_through_sparse_startup(&mut receiver, 0);
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(first.samples)));
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(second.samples)));
        assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
        assert_eq!(receiver.enqueue(packet(0, 1, 0.0)), Ok(Enqueue::Late));
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(fourth.samples)));
    }

    #[test]
    fn five_streams_remain_independent_with_bounded_recovery() {
        let mut receiver = Receiver::new();
        for stream in 0..MAX_STREAMS as u8 {
            let payload = packet(stream, 10, f32::from(stream) / 8.0);
            assert_eq!(receiver.enqueue(payload), Ok(Enqueue::Queued));
        }
        assert_eq!(
            receiver.enqueue(packet(0, 1000, 0.5)),
            Ok(Enqueue::TooFarAhead)
        );
        assert_eq!(
            receiver.enqueue(packet(0, 11, f32::NAN)),
            Err(PacketError::NonFinite)
        );
        for stream in 0..MAX_STREAMS as u8 {
            wait_through_sparse_startup(&mut receiver, stream);
            let payload = packet(stream, 10, f32::from(stream) / 8.0);
            assert_eq!(
                receiver.playout(stream),
                Ok(Playout::Audio(payload.samples))
            );
        }
        // A far-ahead datagram cannot slide a live stream's playout window.
        // Once the stream starves, it can recover without reviving old audio.
        for _ in 0..RECEIVE_WINDOW_PACKETS {
            assert_eq!(receiver.playout(0), Ok(Playout::Concealed));
        }
        assert_eq!(receiver.playout(0), Ok(Playout::Waiting));
        assert_eq!(receiver.enqueue(packet(0, 10, 0.5)), Ok(Enqueue::Late));
        let resumed = packet(0, 1000, 0.25);
        assert_eq!(receiver.enqueue(resumed.clone()), Ok(Enqueue::Queued));
        wait_through_sparse_startup(&mut receiver, 0);
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(resumed.samples)));
        assert_eq!(receiver.playout(4), Ok(Playout::Concealed));
    }

    #[test]
    fn shifting_startup_window_discards_aliased_tail_and_reset_clears_floor() {
        let mut receiver = Receiver::new();
        let first = packet(0, 0, 0.125);
        let earlier = packet(0, u32::MAX, 0.25);
        let aliased = packet(0, RECEIVE_WINDOW_PACKETS as u32 - 1, 0.5);
        assert_eq!(receiver.enqueue(first.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(aliased.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(earlier.clone()), Ok(Enqueue::Queued));
        assert_eq!(receiver.enqueue(aliased), Ok(Enqueue::TooFarAhead));
        wait_through_sparse_startup(&mut receiver, 0);
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(earlier.samples)));
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(first.samples)));
        receiver.reset(0).unwrap();
        assert_eq!(receiver.enqueue(earlier.clone()), Ok(Enqueue::Queued));
        wait_through_sparse_startup(&mut receiver, 0);
        assert_eq!(receiver.playout(0), Ok(Playout::Audio(earlier.samples)));
    }
}
