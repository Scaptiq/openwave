//! Deterministic soundboard playback over decoded 48 kHz stereo frames.
//! Import/resampling, persistence and device IO belong to the runtime layer.
use crate::model::{OperationError, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
pub mod library;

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
    frames: Arc<[[f32; 2]]>,
}
impl Clip {
    pub fn new(id: String, frames: Vec<[f32; 2]>) -> Result<Self> {
        if id.is_empty()
            || id.len() > 128
            || id.contains('\0')
            || frames.is_empty()
            || frames
                .iter()
                .flatten()
                .any(|sample| !sample.is_finite() || sample.abs() > 1.0)
        {
            return Err(OperationError::invalid(
                "Invalid soundboard clip identity or PCM",
            ));
        }
        Ok(Self {
            id,
            frames: frames.into(),
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn frame_count(&self) -> usize {
        self.frames.len()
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
        self.validate_frames(clip.frames.len())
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

    /// Sum active voices into the supplied buffer. No allocation, files or locks
    /// are needed while rendering. Fades are linear and restart on each loop.
    /// Summed levels are not normalized; downstream mix headroom still applies.
    pub fn render(&mut self, output: &mut [[f32; 2]]) {
        output.fill([0.0; 2]);
        for voice in &mut self.voices {
            let p = voice.playback;
            for frame in output.iter_mut() {
                if voice.cursor == p.end {
                    if p.mode == PlaybackMode::Loop {
                        voice.cursor = p.start;
                    } else {
                        break;
                    }
                }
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
                for (out, sample) in frame.iter_mut().zip(voice.clip.frames[voice.cursor]) {
                    *out += sample * gain;
                }
                voice.cursor += 1;
            }
        }
        self.voices.retain(|voice| {
            voice.playback.mode == PlaybackMode::Loop || voice.cursor < voice.playback.end
        });
    }
}
