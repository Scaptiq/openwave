//! Deterministic soundboard playback over decoded 48 kHz stereo frames.
//! Import/resampling, persistence and device IO belong to the runtime layer.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
pub mod artwork;
pub mod library;
mod waveform;
pub use waveform::{Waveform, WaveformPeak};

pub const SAMPLE_RATE: u32 = 48_000;
pub const MAX_VOICES: usize = 64;

/// One bag per category. Randomness is supplied by the runtime, keeping tests
/// reproducible without choosing a predictable production random generator.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct ShuffleBag {
    remaining: Vec<String>,
    played: std::collections::BTreeSet<String>,
    last: Option<String>,
}
impl ShuffleBag {
    /// Play every current member once before refilling. Additions join the
    /// current cycle; removed entries cannot be selected. Reordering the UI
    /// does not reset a cycle. With two or more choices, avoid an immediate
    /// repeat across cycle boundaries as well.
    pub fn next(
        &mut self,
        members: &[String],
        mut choose: impl FnMut(usize) -> usize,
    ) -> Result<Option<String>> {
        let unique: std::collections::BTreeSet<_> = members.iter().cloned().collect();
        if unique.len() != members.len()
            || members
                .iter()
                .any(|id| id.is_empty() || id.len() > 128 || id.contains('\0'))
        {
            return Err(OperationError::invalid(
                "Invalid soundboard shuffle members",
            ));
        }
        if members.is_empty() {
            *self = Self::default();
            return Ok(None);
        }
        let mut candidate = self.clone();
        candidate.remaining.retain(|id| unique.contains(id));
        candidate.played.retain(|id| unique.contains(id));
        for id in &unique {
            if !candidate.played.contains(id) && !candidate.remaining.contains(id) {
                candidate.remaining.push(id.clone());
            }
        }
        if candidate.remaining.is_empty() {
            candidate.remaining.extend(unique);
            candidate.played.clear();
        }
        let choices: Vec<_> = candidate
            .remaining
            .iter()
            .enumerate()
            .filter(|(_, id)| candidate.remaining.len() == 1 || candidate.last.as_ref() != Some(id))
            .map(|(index, _)| index)
            .collect();
        let picked = choose(choices.len());
        let Some(&index) = choices.get(picked) else {
            return Err(OperationError::invalid(
                "Shuffle selector returned an invalid choice",
            ));
        };
        let id = candidate.remaining.swap_remove(index);
        candidate.played.insert(id.clone());
        candidate.last = Some(id.clone());
        *self = candidate;
        Ok(Some(id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    PlayStop,
    Restart,
    Overlap,
    Loop,
}

#[derive(Clone, Debug)]
pub struct Clip {
    id: String,
    frames: usize,
    source: Arc<dyn PcmSource>,
}

/// Immutable, positional 48 kHz stereo PCM. Runtime implementations may perform
/// disk IO, so their player must render on a worker, not a device callback.
pub trait PcmSource: std::fmt::Debug + Send + Sync {
    fn frame_count(&self) -> usize;
    fn read_frames(&self, start: usize, output: &mut [[f32; 2]]) -> Result<usize>;
}

#[derive(Debug)]
struct MemoryPcm(Vec<[f32; 2]>);
impl PcmSource for MemoryPcm {
    fn frame_count(&self) -> usize {
        self.0.len()
    }
    fn read_frames(&self, start: usize, output: &mut [[f32; 2]]) -> Result<usize> {
        let available = self
            .0
            .get(start..)
            .ok_or_else(|| OperationError::invalid("Invalid PCM position"))?;
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }
}
impl Clip {
    pub fn new(id: String, frames: Vec<[f32; 2]>) -> Result<Self> {
        if frames
            .iter()
            .flatten()
            .any(|sample| !sample.is_finite() || sample.abs() > f32::MAX / MAX_VOICES as f32)
        {
            return Err(OperationError::invalid("Invalid soundboard PCM"));
        }
        Self::from_source(id, Arc::new(MemoryPcm(frames)))
    }

    /// Keep a source alive for every overlapping voice without loading it all.
    /// Samples are checked again during rendering, including streamed sources.
    pub fn from_source(id: String, source: Arc<dyn PcmSource>) -> Result<Self> {
        let frames = source.frame_count();
        if id.is_empty() || id.len() > 128 || id.contains('\0') || frames == 0 {
            return Err(OperationError::invalid(
                "Invalid soundboard clip identity or length",
            ));
        }
        Ok(Self { id, frames, source })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn frame_count(&self) -> usize {
        self.frames
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playback {
    pub mode: PlaybackMode,
    /// Half-open decoded frame range; end is excluded.
    pub start: usize,
    pub end: usize,
    pub fade_in: usize,
    pub fade_out: usize,
    pub gain: f32,
}
impl Playback {
    fn validate(&self, clip: &Clip) -> Result<()> {
        self.validate_frames(clip.frames)
    }
    pub fn validate_frames(&self, frames: usize) -> Result<()> {
        if self.start >= self.end
            || self.end > frames
            || self.fade_in > self.end - self.start
            || self.fade_out > self.end - self.start
            || !self.gain.is_finite()
            || !(0.0..=1.0).contains(&self.gain)
        {
            return Err(OperationError::invalid(
                "Invalid soundboard trim, fade or gain",
            ));
        }
        Ok(())
    }
}

/// Rendered source position of one voice, in 48 kHz frames. Voices are ordered
/// oldest first; this is producer progress, not the device's audible playhead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VoiceProgress {
    pub sound: String,
    pub position: usize,
    pub start: usize,
    pub end: usize,
}

struct Voice {
    clip: Arc<Clip>,
    playback: Playback,
    cursor: usize,
}
pub struct Player {
    voices: Vec<Voice>,
    multiple: bool,
    gain: f32,
}
impl Default for Player {
    fn default() -> Self {
        Self {
            voices: Vec::new(),
            multiple: false,
            gain: 1.0,
        }
    }
}
impl Player {
    /// Controls subsequent triggers; changing this option does not cut active audio.
    pub fn set_multiple(&mut self, enabled: bool) {
        self.multiple = enabled;
    }
    pub fn set_gain(&mut self, gain: f32) -> Result<()> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err(OperationError::invalid("Invalid soundboard master gain"));
        }
        self.gain = gain;
        Ok(())
    }
    pub fn active_voices(&self) -> usize {
        self.voices.len()
    }
    pub fn progress(&self) -> Vec<VoiceProgress> {
        self.voices
            .iter()
            .map(|voice| VoiceProgress {
                sound: voice.clip.id.clone(),
                position: voice.cursor,
                start: voice.playback.start,
                end: voice.playback.end,
            })
            .collect()
    }
    pub fn stop_all(&mut self) {
        self.voices.clear();
    }
    pub fn stop(&mut self, id: &str) {
        self.voices.retain(|voice| voice.clip.id != id);
    }

    /// Validate before changing existing playback. A full overlap pool rejects
    /// the new trigger rather than silently stealing an already-playing voice.
    pub fn trigger(&mut self, clip: Arc<Clip>, playback: Playback) -> Result<()> {
        playback.validate(&clip)?;
        let same = self
            .voices
            .iter()
            .filter(|voice| voice.clip.id == clip.id)
            .count();
        if same > 0 && matches!(playback.mode, PlaybackMode::PlayStop | PlaybackMode::Loop) {
            self.stop(&clip.id);
            return Ok(());
        }
        let retained = self
            .voices
            .iter()
            .filter(|voice| {
                let same = voice.clip.id == clip.id;
                (self.multiple || same) && !(same && playback.mode == PlaybackMode::Restart)
            })
            .count();
        if retained >= MAX_VOICES {
            return Err(OperationError::unavailable(
                "Soundboard overlap limit reached",
            ));
        }
        self.voices.retain(|voice| {
            let same = voice.clip.id == clip.id;
            (self.multiple || same) && !(same && playback.mode == PlaybackMode::Restart)
        });
        self.voices.push(Voice {
            cursor: playback.start,
            clip,
            playback,
        });
        Ok(())
    }

    /// Sum active voices using bounded positional reads. Source IO belongs on a
    /// worker. Fades restart on each loop; levels are not normalized. On a read
    /// or numerical failure, stop playback, silence the whole block and report
    /// the error instead of sending partial or non-finite audio downstream.
    pub fn render(&mut self, output: &mut [[f32; 2]]) -> Result<()> {
        output.fill([0.0; 2]);
        if let Err(error) = self.render_inner(output) {
            self.stop_all();
            output.fill([0.0; 2]);
            return Err(error);
        }
        self.voices.retain(|voice| {
            voice.playback.mode == PlaybackMode::Loop || voice.cursor < voice.playback.end
        });
        Ok(())
    }

    fn render_inner(&mut self, output: &mut [[f32; 2]]) -> Result<()> {
        let mut buffer = [[0.0; 2]; 256];
        for voice in &mut self.voices {
            let p = voice.playback;
            let mut written = 0;
            while written < output.len() {
                if voice.cursor == p.end {
                    if p.mode == PlaybackMode::Loop {
                        voice.cursor = p.start;
                    } else {
                        break;
                    }
                }
                let count = (p.end - voice.cursor)
                    .min(output.len() - written)
                    .min(buffer.len());
                if voice
                    .clip
                    .source
                    .read_frames(voice.cursor, &mut buffer[..count])?
                    != count
                {
                    return Err(OperationError::unavailable(
                        "Soundboard PCM ended before its declared length",
                    ));
                }
                for (frame, samples) in output[written..written + count]
                    .iter_mut()
                    .zip(&buffer[..count])
                {
                    let position = voice.cursor - p.start;
                    let remaining = p.end - voice.cursor - 1;
                    let fade_in = if p.fade_in == 0 {
                        1.0
                    } else {
                        (position as f32 / p.fade_in as f32).min(1.0)
                    };
                    let fade_out = if p.fade_out == 0 {
                        1.0
                    } else {
                        (remaining as f32 / p.fade_out as f32).min(1.0)
                    };
                    let gain = p.gain * self.gain * fade_in * fade_out;
                    for (out, sample) in frame.iter_mut().zip(samples) {
                        if !sample.is_finite() {
                            return Err(OperationError::invalid(
                                "Soundboard PCM contains a non-finite sample",
                            ));
                        }
                        *out += sample * gain;
                        if !out.is_finite() {
                            return Err(OperationError::invalid(
                                "Soundboard sum exceeded the PCM range",
                            ));
                        }
                    }
                    voice.cursor += 1;
                }
                written += count;
            }
        }
        Ok(())
    }
}
