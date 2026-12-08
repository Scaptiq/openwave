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

/// Waiting and Concealed both request silence. The latter counts a loss in
/// an active stream. Nothing allocates in the encode, decode or playout paths.
#[derive(Debug, PartialEq)]
#[allow(clippy::large_enum_variant)] // Inline samples keep playout allocation-free.
pub enum Playout {
    Audio(StereoBlock),
    Waiting,
    Concealed,
}

struct Slot {
    sequence: u32,
    samples: StereoBlock,
}

struct PreRoll {
    first: u32,
    ticks: usize,
}

struct Lane {
    slots: Box<[Option<Slot>]>,
    queued: usize,
    next: Option<u32>,
    last_played: Option<u32>,
    pre_roll: Option<PreRoll>,
    losses: usize,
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
            last_played: None,
            pre_roll: None,
            losses: 0,
        }
    }

    fn reset(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
        self.queued = 0;
        self.next = None;
        self.last_played = None;
        self.pre_roll = None;
        self.losses = 0;
    }

    fn enqueue(&mut self, packet: MediaPacket) -> Enqueue {
        let sequence = packet.sequence;
        if self
            .last_played
            .is_some_and(|last| distance(sequence, last) <= 0)
        {
            return Enqueue::Late;
        }
        match self.next {
            None => {
                self.next = Some(sequence);
                self.pre_roll = Some(PreRoll {
                    first: sequence,
                    ticks: 0,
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
                ahead if ahead as usize >= RECEIVE_WINDOW_PACKETS => return Enqueue::TooFarAhead,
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

    fn playout(&mut self) -> Playout {
        let Some(next) = self.next else {
            return Playout::Waiting;
        };
        if let Some(warmup) = &mut self.pre_roll {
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
        self.next = Some(next.wrapping_add(1));
        if let Some(item) = self.slots[slot(next)].take() {
            debug_assert_eq!(item.sequence, next);
            self.queued -= 1;
            self.losses = 0;
            self.last_played = Some(next);
            return Playout::Audio(item.samples);
        }
        self.losses += 1;
        if self.losses >= RECEIVE_WINDOW_PACKETS && self.queued == 0 {
            // After a fully empty loss window, re-anchor on resumed traffic.
            // Keep the last rendered sequence as a floor against old packets.
            self.next = None;
            self.losses = 0;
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
