//! Wave XLR MK.2 EQ wire codec. Callers must establish firmware support before writing.
//! Layout evidence: OpenXLR docs/mk2-eq-findings.md at
//! 7f2f512b312851a044bd08b6da607b4c218a64bf; independently implemented here.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    HighPass,
    LowShelf,
    Bell,
    Notch,
    HighShelf,
    LowPass,
}

impl Filter {
    fn wire(self) -> u8 {
        match self {
            Self::HighPass => 0,
            Self::LowShelf => 1,
            Self::Bell => 2,
            Self::Notch => 3,
            Self::HighShelf => 4,
            Self::LowPass => 5,
        }
    }
    fn decode(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::HighPass,
            1 => Self::LowShelf,
            2 => Self::Bell,
            3 => Self::Notch,
            4 => Self::HighShelf,
            5 => Self::LowPass,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Band {
    pub enabled: bool,
    pub filter: Filter,
    pub gain_db: f64,
    pub frequency_hz: f64,
    pub q: f64,
}

impl Band {
    pub fn validate(self) -> Result<()> {
        self.encoded().map(|_| ())
    }

    fn encoded(self) -> Result<[u8; 5]> {
        if !self.gain_db.is_finite() || !self.frequency_hz.is_finite() || !self.q.is_finite() {
            return Err(OperationError::invalid("EQ values must be finite"));
        }
        let gain = (self.gain_db.clamp(-20.0, 20.0) * 4.0).round_ties_even() as i8;
        let frequency =
            (self.frequency_hz.clamp(20.0, 20000.0).round_ties_even() as u16).to_le_bytes();
        let q = (self.q.clamp(0.1, 10.0).log10() * 64.0).round_ties_even() as i8;
        Ok([
            (self.filter.wire() << 1) | u8::from(self.enabled),
            gain as u8,
            frequency[0],
            frequency[1],
            q as u8,
        ])
    }

    /// Patch one band without changing unknown flags or any other setting.
    pub fn write(self, bytes: &mut [u8; 38], index: usize) -> Result<()> {
        if index >= 4 {
            return Err(OperationError::invalid("EQ band index must be below four"));
        }
        let mut encoded = self.encoded()?;
        let offset = 18 + index * 5;
        encoded[0] |= bytes[offset] & 0xf0;
        bytes[offset..offset + 5].copy_from_slice(&encoded);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Equalizer {
    pub enabled: bool,
    pub bands: [Band; 4],
}

impl Equalizer {
    /// Calibration review must show the exact values that will be written.
    /// Unlike manual slider normalization, never clamp or quantize silently.
    pub fn validate_exact(self) -> Result<()> {
        let mut bytes = [0; 38];
        set_enabled(&mut bytes, self.enabled);
        for (index, band) in self.bands.into_iter().enumerate() {
            band.write(&mut bytes, index)?;
        }
        if decode(&bytes) != Some(self) {
            return Err(OperationError::invalid(
                "Calibration EQ must use exact supported values",
            ));
        }
        Ok(())
    }
}

/// Reject unknown observations instead of coercing them into a writable state.
pub fn decode(bytes: &[u8; 38]) -> Option<Equalizer> {
    let mut bands = Vec::with_capacity(4);
    for offset in [18, 23, 28, 33] {
        let gain = bytes[offset + 1] as i8;
        let frequency = u16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]);
        let q = bytes[offset + 4] as i8;
        if !(-80..=80).contains(&gain)
            || !(20..=20000).contains(&frequency)
            || !(-64..=64).contains(&q)
        {
            return None;
        }
        bands.push(Band {
            enabled: bytes[offset] & 1 != 0,
            filter: Filter::decode((bytes[offset] >> 1) & 7)?,
            gain_db: f64::from(gain) / 4.0,
            frequency_hz: f64::from(frequency),
            q: 10_f64.powf(f64::from(q) / 64.0),
        });
    }
    Some(Equalizer {
        enabled: bytes[2] & 1 != 0,
        bands: bands.try_into().ok()?,
    })
}

pub fn set_enabled(bytes: &mut [u8; 38], enabled: bool) {
    bytes[2] = (bytes[2] & !1) | u8::from(enabled);
}
