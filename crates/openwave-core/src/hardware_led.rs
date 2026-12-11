//! MK.2 LED block codec; firmware-scoped wire evidence: docs/protocol.md.
//! This module performs no transfers. The device owner must gate model/firmware.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};

pub const BLOCK: u16 = 0x16;
pub const LENGTH: usize = 61;
/// Byte 60 tracks the physical dial mode (observed on firmware 1.0.15).
const DIAL_MODE: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BrightnessTarget {
    Ring,
    Meter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Mode {
    Gain,
    Headphones,
    Monitor,
    /// Ring color while the microphone is muted (Wave Link `/mute_background`).
    Mute,
}

impl Mode {
    fn offset(self) -> usize {
        match self {
            Self::Gain => 11,
            Self::Headphones => 19,
            Self::Monitor => 27,
            Self::Mute => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// Only the measured 3..=100 percent range; zero/off is not established.
    Brightness {
        target: BrightnessTarget,
        percent: u8,
    },
    Color {
        mode: Mode,
        rgb: Rgb,
    },
}

impl Change {
    pub fn validate(self) -> Result<()> {
        if let Self::Brightness { percent, .. } = self
            && !(3..=100).contains(&percent)
        {
            return Err(OperationError::invalid(
                "MK.2 LED brightness must be 3..100 percent",
            ));
        }
        Ok(())
    }
}

/// Raw observations retain unusual brightness and mixed RGBW values exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub white: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedBlock {
    bytes: [u8; LENGTH],
}

impl LedBlock {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            bytes: bytes
                .try_into()
                .map_err(|_| OperationError::invalid("MK.2 LEDs require exactly 61 bytes"))?,
        })
    }
    pub fn as_bytes(&self) -> &[u8; LENGTH] {
        &self.bytes
    }
    pub fn brightness_raw(&self, target: BrightnessTarget) -> u8 {
        self.bytes[match target {
            BrightnessTarget::Ring => 0,
            BrightnessTarget::Meter => 2,
        }]
    }
    /// The mode the physical dial currently controls; unrecognised values are `None`.
    pub fn dial_mode(&self) -> Option<crate::protocol::KnobMode> {
        use crate::protocol::KnobMode;
        match self.bytes[DIAL_MODE] {
            1 => Some(KnobMode::Gain),
            3 => Some(KnobMode::Headphones),
            4 => Some(KnobMode::MonitorMix),
            _ => None,
        }
    }
    pub fn color(&self, mode: Mode) -> Color {
        let at = mode.offset();
        Color {
            blue: self.bytes[at],
            green: self.bytes[at + 1],
            red: self.bytes[at + 2],
            white: self.bytes[at + 3],
        }
    }
    /// Validate the complete edit first; failure leaves the block unchanged.
    pub fn apply(&mut self, changes: &[Change]) -> Result<()> {
        for change in changes {
            change.validate()?;
        }
        for change in changes {
            match *change {
                Change::Brightness { target, percent } => {
                    let at = match target {
                        BrightnessTarget::Ring => 0,
                        BrightnessTarget::Meter => 2,
                    };
                    self.bytes[at] = ((u16::from(percent) * 255 + 50) / 100).max(8) as u8;
                }
                Change::Color { mode, rgb } => {
                    let at = mode.offset();
                    let slot = if rgb
                        == (Rgb {
                            red: 255,
                            green: 255,
                            blue: 255,
                        }) {
                        [0, 0, 0, 255]
                    } else {
                        [rgb.blue, rgb.green, rgb.red, 0]
                    };
                    self.bytes[at..at + 4].copy_from_slice(&slot);
                }
            }
        }
        Ok(())
    }
}
