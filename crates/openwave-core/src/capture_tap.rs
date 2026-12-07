//! Read-only MK.2 USB capture selection; firmware scope is documented in docs/protocol.md.
use crate::model::{OperationError, Result};

pub const BLOCK: u16 = 1;
pub const LENGTH: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTap {
    BeforeDsp,
    AfterDsp { selector: u8 },
    Unknown,
}

impl std::fmt::Display for CaptureTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeDsp => f.write_str("Before hardware DSP (selector 0)"),
            Self::AfterDsp { selector } => write!(f, "After hardware DSP (selector {selector})"),
            Self::Unknown => f.write_str("Unknown (selector 3)"),
        }
    }
}

pub fn decode(bytes: &[u8]) -> Result<CaptureTap> {
    let bytes: &[u8; LENGTH] = bytes
        .try_into()
        .map_err(|_| OperationError::invalid("MK.2 capture tap requires exactly 6 bytes"))?;
    Ok(match bytes[4] & 3 {
        0 => CaptureTap::BeforeDsp,
        selector @ (1 | 2) => CaptureTap::AfterDsp { selector },
        _ => CaptureTap::Unknown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_measured_bits_determine_the_tap() {
        for raw in 0..=u8::MAX {
            let mut bytes = [0xa5; LENGTH];
            bytes[4] = raw;
            let expected = match raw & 3 {
                0 => CaptureTap::BeforeDsp,
                selector @ (1 | 2) => CaptureTap::AfterDsp { selector },
                _ => CaptureTap::Unknown,
            };
            assert_eq!(decode(&bytes).unwrap(), expected);
            for offset in [0, 1, 2, 3, 5] {
                bytes[offset] ^= 0xff;
                assert_eq!(decode(&bytes).unwrap(), expected);
            }
        }
        for length in 0..=12 {
            assert_eq!(decode(&vec![0; length]).is_ok(), length == LENGTH);
        }
    }
}
