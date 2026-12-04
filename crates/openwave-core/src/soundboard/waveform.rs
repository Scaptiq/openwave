use super::{Clip, MAX_VOICES};
use crate::model::{OperationError, Result};

/// A peak envelope over the complete decoded source, before trim, gain or fades.
/// Stereo channels are combined by extrema, never averaged (which could cancel).
#[derive(Clone, Debug, PartialEq)]
pub struct Waveform {
    pub frames: usize,
    pub peaks: Vec<WaveformPeak>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveformPeak {
    pub min: f32,
    pub max: f32,
}

impl Clip {
    /// Worker-thread analysis with bounded memory. Check cancellation/deadlines
    /// between reads; a blocking source read itself cannot be interrupted here.
    /// Each bin covers [floor(i*frames/bins), floor((i+1)*frames/bins)).
    pub fn waveform(
        &self,
        points: usize,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Waveform> {
        if !(1..=4096).contains(&points) {
            return Err(OperationError::invalid(
                "Waveform resolution must be between 1 and 4096",
            ));
        }
        check()?;
        let bins = points.min(self.frames);
        let mut peaks = Vec::with_capacity(bins);
        let mut buffer = [[0.0; 2]; 256];
        for bin in 0..bins {
            let mut cursor = (bin as u128 * self.frames as u128 / bins as u128) as usize;
            let end = ((bin + 1) as u128 * self.frames as u128 / bins as u128) as usize;
            let mut peak = WaveformPeak {
                min: f32::INFINITY,
                max: f32::NEG_INFINITY,
            };
            while cursor < end {
                check()?;
                let count = (end - cursor).min(buffer.len());
                let block = &mut buffer[..count];
                if self.source.read_frames(cursor, block)? != count {
                    return Err(OperationError::unavailable(
                        "Sound ended while building its waveform",
                    ));
                }
                for &sample in block.iter().flatten() {
                    if !sample.is_finite() || sample.abs() > f32::MAX / MAX_VOICES as f32 {
                        return Err(OperationError::invalid("Invalid soundboard PCM"));
                    }
                    peak.min = peak.min.min(sample);
                    peak.max = peak.max.max(sample);
                }
                cursor += count;
            }
            peaks.push(peak);
        }
        check()?;
        Ok(Waveform {
            frames: self.frames,
            peaks,
        })
    }
}
