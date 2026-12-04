//! Read-only MK.2 vendor meters. Wire evidence and limits: docs/protocol.md.
use crate::model::{OperationError, Result};

pub const BLOCK: u16 = 2;
pub const LENGTH: usize = 21;

/// None denotes the device's measurement floor, not a failed USB read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stereo {
    pub left_dbfs: Option<f32>,
    pub right_dbfs: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dynamics {
    /// Positive attenuation in dB.
    pub reduction_db: f32,
    pub detector_dbfs: Option<f32>,
    pub output_dbfs: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meters {
    pub input: Stereo,
    pub headphones: Stereo,
    pub usb: Stereo,
    pub expander: Dynamics,
    pub compressor: Dynamics,
    pub processed: Stereo,
    pub after_insert: Stereo,
    pub monitor: Stereo,
}

fn level(byte: u8) -> Option<f32> {
    (byte < 240).then_some(-f32::from(byte) / 4.0)
}

/// Caller establishes the same model/firmware gate as hardware_status first.
pub fn decode(bytes: &[u8]) -> Result<Meters> {
    let b: &[u8; LENGTH] = bytes
        .try_into()
        .map_err(|_| OperationError::invalid("MK.2 meters require exactly 21 bytes"))?;
    let stereo = |offset: usize| Stereo {
        left_dbfs: level(b[offset]),
        right_dbfs: level(b[offset + 1]),
    };
    let dynamics = |offset: usize| Dynamics {
        reduction_db: f32::from(b[offset]) / 4.0,
        detector_dbfs: level(b[offset + 1]),
        output_dbfs: level(b[offset + 2]),
    };
    Ok(Meters {
        input: stereo(0),
        headphones: stereo(2),
        usb: stereo(4),
        expander: dynamics(8),
        compressor: dynamics(11),
        processed: stereo(15),
        after_insert: stereo(17),
        monitor: stereo(19),
    })
}
