//! Read-only Wave XLR MK.2 status; wire evidence and limits: docs/protocol.md.
use crate::{
    model::{OperationError, Result},
    profiles::ProfileId,
};

pub const BLOCK: u16 = 6;
pub const LENGTH: usize = 17;

pub fn supported(profile: ProfileId, firmware: &str) -> bool {
    let version = firmware
        .split('.')
        .map(str::parse::<u8>)
        .collect::<std::result::Result<Vec<_>, _>>();
    profile == ProfileId::WaveXlrMk2
        && version.is_ok_and(|v| v.len() == 3 && v[0] == 1 && (v[1], v[2]) >= (0, 15))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub microphone_connected: bool,
    pub headphones_connected: bool,
    pub sample_rate_hz: u32,
    pub storing_settings: bool,
    /// An uncalibrated detection reading, never an audio level.
    pub microphone_detection_raw: u16,
}

/// Caller must establish model and firmware support before requesting the block.
pub fn decode(bytes: &[u8]) -> Result<Status> {
    let bytes: &[u8; LENGTH] = bytes
        .try_into()
        .map_err(|_| OperationError::invalid("MK.2 status requires exactly 17 bytes"))?;
    Ok(Status {
        microphone_connected: bytes[0] & 1 != 0,
        headphones_connected: bytes[0] & 2 != 0,
        sample_rate_hz: u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]),
        storing_settings: bytes[14] & 1 != 0,
        microphone_detection_raw: u16::from_le_bytes([bytes[15], bytes[16]]),
    })
}
