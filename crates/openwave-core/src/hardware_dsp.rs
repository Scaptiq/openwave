//! MK.2 dynamics wire fields, independently encoded from the documented layout.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DspParameter {
    ExpanderThreshold,
    ExpanderRatio,
    ExpanderAttack,
    ExpanderRelease,
    ExpanderRange,
    CompressorThreshold,
    CompressorRatio,
    CompressorAttack,
    CompressorRelease,
    CompressorMakeup,
}

pub type Dynamics = BTreeMap<DspParameter, f64>;

impl DspParameter {
    /// Whether this parameter belongs to the compressor (else the expander).
    pub const fn is_compressor(self) -> bool {
        matches!(
            self,
            Self::CompressorThreshold
                | Self::CompressorRatio
                | Self::CompressorAttack
                | Self::CompressorRelease
                | Self::CompressorMakeup
        )
    }

    pub const ALL: [Self; 10] = [
        Self::ExpanderThreshold,
        Self::ExpanderRatio,
        Self::ExpanderAttack,
        Self::ExpanderRelease,
        Self::ExpanderRange,
        Self::CompressorThreshold,
        Self::CompressorRatio,
        Self::CompressorAttack,
        Self::CompressorRelease,
        Self::CompressorMakeup,
    ];

    // Offset, byte width, wire units per user unit, minimum, maximum, title, suffix.
    fn spec(self) -> (usize, usize, f64, f64, f64, &'static str, &'static str) {
        match self {
            Self::ExpanderThreshold => (3, 1, 1.0, -60.0, -1.0, "Expander Threshold", "dB"),
            Self::ExpanderRatio => (4, 1, 16.0, 1.0, 3.0, "Expander Ratio", ":1"),
            Self::ExpanderAttack => (5, 2, 1.0, 1.0, 200.0, "Expander Attack", "ms"),
            Self::ExpanderRelease => (7, 2, 1.0, 10.0, 1000.0, "Expander Release", "ms"),
            Self::ExpanderRange => (9, 1, 1.0, 0.0, 60.0, "Expander Range", "dB"),
            Self::CompressorThreshold => (11, 1, 1.0, -60.0, -1.0, "Compressor Threshold", "dB"),
            Self::CompressorRatio => (12, 1, 1.0, 1.0, 20.0, "Compressor Ratio", ":1"),
            Self::CompressorAttack => (13, 2, 1.0, 1.0, 300.0, "Compressor Attack", "ms"),
            Self::CompressorRelease => (15, 2, 1.0, 50.0, 1000.0, "Compressor Release", "ms"),
            Self::CompressorMakeup => (17, 1, 1.0, 0.0, 20.0, "Compressor Makeup", "dB"),
        }
    }

    pub fn title(self) -> &'static str {
        self.spec().5
    }
    pub fn suffix(self) -> &'static str {
        self.spec().6
    }
    pub fn bounds(self) -> (f64, f64, f64) {
        let (_, _, scale, low, high, _, _) = self.spec();
        (low, high, 1.0 / scale)
    }
    pub fn normalize(self, value: f64) -> Result<f64> {
        if !value.is_finite() {
            return Err(OperationError::invalid("DSP value must be finite"));
        }
        let (_, _, scale, low, high, _, _) = self.spec();
        Ok((value.clamp(low, high) * scale).round_ties_even() / scale)
    }
    pub fn write(self, bytes: &mut [u8; 38], value: f64) -> Result<()> {
        let value = self.normalize(value)?;
        let (offset, width, scale, low, _, _, _) = self.spec();
        if width == 2 {
            bytes[offset..offset + 2].copy_from_slice(&((value * scale) as u16).to_le_bytes());
        } else if low < 0.0 {
            bytes[offset] = value as i8 as u8;
        } else {
            bytes[offset] = (value * scale) as u8;
        }
        Ok(())
    }
}

/// Unknown or out-of-range observations are not silently normalized into a writable layout.
pub fn decode(bytes: &[u8; 38]) -> Option<Dynamics> {
    DspParameter::ALL
        .into_iter()
        .map(|parameter| {
            let (offset, width, scale, low, high, _, _) = parameter.spec();
            let raw = if width == 2 {
                f64::from(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]))
            } else if low < 0.0 {
                f64::from(bytes[offset] as i8)
            } else {
                f64::from(bytes[offset])
            };
            let value = raw / scale;
            (low..=high).contains(&value).then_some((parameter, value))
        })
        .collect()
}
