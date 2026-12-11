use serde::{Deserialize, Serialize};

use crate::{
    effects::{FxSettings, capture_channels},
    model::{OperationError, Result},
};

/// Input settings shared by both measurement phases, checked by the USB owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputReference {
    pub gain_raw: u16,
    pub muted: bool,
    pub phantom: Option<bool>,
}
impl InputReference {
    pub fn from_state(state: &crate::protocol::DeviceState) -> Self {
        Self {
            gain_raw: state.gain_raw,
            muted: state.muted,
            phantom: state.phantom,
        }
    }
}

pub const RATE: u32 = 48_000;
pub const WINDOW_FRAMES: usize = 800;
pub const MIN_WINDOWS: usize = 30;
pub const FLOOR_SECONDS: u32 = 3;
pub const SPEECH_SECONDS: u32 = 5;
pub const GRACE_SECONDS: u32 = 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub peaks_db: Vec<f64>,
    pub balance: f64,
    pub sub_db: f64,
    pub voice_low_db: f64,
    pub tilt_db: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeasuredLevels {
    pub floor_db: f64,
    pub quiet_voice_db: f64,
    pub loud_voice_db: f64,
}

/// One-time MK.2 gain candidate. This is OpenWave policy, not Elgato's algorithm.
/// No setting changes until a caller explicitly accepts and verifies the candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct GainProposal {
    pub current_db: u16,
    pub proposed_db: u16,
    pub measured_peak_dbfs: f64,
    pub predicted_peak_dbfs: f64,
    pub predicted_loud_voice_dbfs: f64,
    pub hardware_limited: bool,
}

pub fn propose_mk2_gain(
    floor_peaks_db: &[f64],
    speech_peaks_db: &[f64],
    current_db: u16,
) -> Result<GainProposal> {
    if current_db > 80 {
        return Err(OperationError::invalid(
            "MK.2 microphone gain must be 0..80 dB",
        ));
    }
    let (floor, _, loud_voice) = analyze_levels(floor_peaks_db, speech_peaks_db, false)?;
    let peak = speech_peaks_db
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    // Aim for -12 dBFS loud speech, but retain at least 6 dB for the loudest
    // observed transient and do not boost the measured noise above -25 dBFS.
    // Floor integer gain so quantization cannot consume the requested reserve.
    let change = (-12.0 - loud_voice).min(-6.0 - peak).min(-25.0 - floor);
    let desired = (f64::from(current_db) + change).floor();
    let proposed_db = desired.clamp(0.0, 80.0) as u16;
    let actual_change = f64::from(proposed_db) - f64::from(current_db);
    let predicted_peak_dbfs = peak + actual_change;
    if predicted_peak_dbfs > -6.0 {
        return Err(OperationError::invalid(
            "The microphone is too loud even at minimum gain; move farther away and repeat calibration",
        ));
    }
    Ok(GainProposal {
        current_db,
        proposed_db,
        measured_peak_dbfs: peak,
        predicted_peak_dbfs,
        predicted_loud_voice_dbfs: loud_voice + actual_change,
        hardware_limited: !(0.0..=80.0).contains(&desired),
    })
}

/// Onboard dynamics measured at the current, unchanged microphone gain.
/// Timing, ratios and attenuation range are OpenWave speech presets; they are
/// not inferred from peak windows and do not reproduce a vendor algorithm.
#[derive(Clone, Debug, PartialEq)]
pub struct Mk2DynamicsProposal {
    pub measured: MeasuredLevels,
    pub parameters: crate::hardware_dsp::Dynamics,
}

/// Complete, exactly representable hardware values in DspParameter::ALL order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mk2DynamicsSettings(pub [f64; 10]);
impl Mk2DynamicsSettings {
    pub fn from_dynamics(values: &crate::hardware_dsp::Dynamics) -> Result<Self> {
        use crate::hardware_dsp::DspParameter;
        if values.len() != DspParameter::ALL.len() {
            return Err(OperationError::invalid("Incomplete calibration dynamics"));
        }
        let settings = Self(DspParameter::ALL.map(|parameter| values[&parameter]));
        settings.validate()?;
        Ok(settings)
    }
    pub fn validate(self) -> Result<()> {
        for (parameter, value) in crate::hardware_dsp::DspParameter::ALL
            .into_iter()
            .zip(self.0)
        {
            if parameter.normalize(value)? != value {
                return Err(OperationError::invalid(
                    "Calibration dynamics must use exact supported values",
                ));
            }
        }
        Ok(())
    }
    pub fn dynamics(self) -> crate::hardware_dsp::Dynamics {
        crate::hardware_dsp::DspParameter::ALL
            .into_iter()
            .zip(self.0)
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mk2DynamicsReference {
    pub input: InputReference,
    pub settings: Mk2DynamicsSettings,
    pub expander: bool,
    pub compressor: bool,
}
impl Mk2DynamicsReference {
    pub fn from_state(state: &crate::protocol::DeviceState) -> Result<Self> {
        let unavailable = || OperationError::invalid("Current MK.2 dynamics are unavailable");
        let reference = Self {
            input: InputReference::from_state(state),
            settings: Mk2DynamicsSettings::from_dynamics(
                state.hardware_dynamics.as_ref().ok_or_else(unavailable)?,
            )?,
            expander: state.expander.ok_or_else(unavailable)?,
            compressor: state.compressor.ok_or_else(unavailable)?,
        };
        reference.validate()?;
        Ok(reference)
    }
    pub fn validate(self) -> Result<()> {
        if self.input.muted || self.input.gain_raw > 80 {
            return Err(OperationError::invalid(
                "Calibration requires an unmuted MK.2 input",
            ));
        }
        self.settings.validate()
    }
}

pub fn propose_mk2_dynamics(
    floor_peaks_db: &[f64],
    speech_peaks_db: &[f64],
) -> Result<Mk2DynamicsProposal> {
    use crate::hardware_dsp::DspParameter::*;
    let (floor, quiet, loud) = analyze_levels(floor_peaks_db, speech_peaks_db, true)?;
    // Round down before wire normalization: rounding toward quiet speech must
    // never consume the six-dB separation reserved for softer syllables.
    let threshold = (floor + 8.0).min(quiet - 6.0).floor();
    let expander = ExpanderThreshold.normalize(threshold)?;
    if expander > quiet - 6.0 {
        return Err(OperationError::invalid(
            "Speech is too quiet for the MK.2 expander range; set microphone gain and repeat calibration",
        ));
    }
    let parameters = [
        (ExpanderThreshold, expander),
        (ExpanderRatio, 2.0),
        (ExpanderAttack, 5.0),
        (ExpanderRelease, 150.0),
        (ExpanderRange, 20.0),
        (CompressorThreshold, (loud - 6.0).floor()),
        (CompressorRatio, 3.0),
        (CompressorAttack, 10.0),
        (CompressorRelease, 150.0),
        // Do not add unmeasured output gain on top of input calibration.
        (CompressorMakeup, 0.0),
    ]
    .into_iter()
    .map(|(parameter, value)| parameter.normalize(value).map(|value| (parameter, value)))
    .collect::<Result<_>>()?;
    Ok(Mk2DynamicsProposal {
        measured: MeasuredLevels {
            floor_db: round_tenth(floor),
            quiet_voice_db: round_tenth(quiet),
            loud_voice_db: round_tenth(loud),
        },
        parameters,
    })
}

/// Only the proposed controls, so accepting calibration preserves other effects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DynamicsProposal {
    pub gate: bool,
    pub gate_thresh: f64,
    pub comp: bool,
    pub comp_thresh: f64,
    pub comp_ratio: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub measured: MeasuredLevels,
    pub fx: DynamicsProposal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToneProposal {
    pub lowcut: u16,
    pub eq_high: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mono: Option<bool>,
}

impl Analysis {
    /// Construct an acceptance candidate without applying or persisting it.
    pub fn proposed_settings(
        &self,
        existing: &FxSettings,
        tone: Option<&ToneProposal>,
    ) -> Result<FxSettings> {
        let mut next = existing.clone();
        next.gate = self.fx.gate;
        next.gate_thresh = self.fx.gate_thresh;
        next.comp = self.fx.comp;
        next.comp_thresh = self.fx.comp_thresh;
        next.comp_ratio = self.fx.comp_ratio;
        if let Some(tone) = tone {
            next.lowcut = tone.lowcut;
            next.eq_high = tone.eq_high;
            next.eq = true;
            if let Some(mono) = tone.mono {
                next.mono = mono;
            }
        }
        next.validated()
    }
}

fn clipping() -> OperationError {
    OperationError::invalid("The microphone is clipping; lower its hardware gain and try again.")
}

/// Complete little-endian signed-16 frames, with the startup transient already dropped.
/// Peaks inspect every channel; tone uses the first highest-energy channel.
pub fn metrics_from_raw(raw: &[u8], channels: u32) -> Result<Metrics> {
    let channels = capture_channels(Some(channels))? as usize;
    let frame_bytes = channels * 2;
    if raw.len() % frame_bytes != 0 {
        return Err(OperationError::invalid(
            "malformed audio: expected complete signed-16 PCM frames",
        ));
    }
    let frames = raw.len() / frame_bytes;
    if frames < WINDOW_FRAMES * MIN_WINDOWS {
        return Err(OperationError::invalid(
            "not enough audio was measured; record at least half a second",
        ));
    }
    let mut energy_sums = [0_u128; 2];
    let mut clipped = 0_usize;
    let mut window_peak = 0_i32;
    let mut peaks_db = Vec::with_capacity(frames / WINDOW_FRAMES);
    for (index, frame) in raw.chunks_exact(frame_bytes).enumerate() {
        for (channel, bytes) in frame.chunks_exact(2).enumerate() {
            let sample = i32::from(i16::from_le_bytes([bytes[0], bytes[1]]));
            clipped += usize::from(sample.abs() >= 32760);
            energy_sums[channel] += (i64::from(sample) * i64::from(sample)) as u128;
            window_peak = window_peak.max(sample.abs());
        }
        if (index + 1) % WINDOW_FRAMES == 0 {
            let peak = f64::from(window_peak) / 32768.0;
            peaks_db.push(20.0 * peak.max(1e-7).log10());
            window_peak = 0;
        }
    }
    if clipped as f64 >= (3.0_f64).max((frames * channels) as f64 * 0.001) {
        return Err(clipping());
    }
    let energies = [
        energy_sums[0] as f64 / frames as f64,
        energy_sums[1] as f64 / frames as f64,
    ];
    let tone_channel = usize::from(channels == 2 && energies[1] > energies[0]);
    let total = energies[tone_channel];
    let balance = if total == 0.0 || channels == 1 {
        1.0
    } else {
        energies[0].min(energies[1]) / total
    };
    let coefficients = [90.0, 180.0, 2000.0]
        .map(|cutoff| (-2.0 * std::f64::consts::PI * cutoff / f64::from(RATE)).exp());
    let mut filter = [0.0; 3];
    let mut accumulators = [0.0; 3];
    // No deinterleaving copy: all three one-pole filters see the same selected track.
    for frame in raw.chunks_exact(frame_bytes) {
        let offset = tone_channel * 2;
        let sample = f64::from(i16::from_le_bytes([frame[offset], frame[offset + 1]]));
        for index in 0..3 {
            let a = coefficients[index];
            filter[index] = (1.0 - a) * sample + a * filter[index];
            accumulators[index] += filter[index] * filter[index];
        }
    }
    let [e90, e180, e2k] = accumulators.map(|energy| energy / frames as f64);
    let db = |energy: f64| 10.0 * (energy.max(1e-9) / total.max(1e-9)).log10();
    Ok(Metrics {
        peaks_db,
        balance,
        sub_db: db(e90),
        voice_low_db: db(e180 - e90),
        tilt_db: db(total - e2k),
    })
}

pub fn analyze_tone(floor: &Metrics, speech: &Metrics) -> Result<ToneProposal> {
    for metrics in [floor, speech] {
        if [
            metrics.balance,
            metrics.sub_db,
            metrics.voice_low_db,
            metrics.tilt_db,
        ]
        .iter()
        .any(|value| !value.is_finite())
        {
            return Err(OperationError::invalid("malformed tone measurements"));
        }
        if !(0.0..=1.0).contains(&metrics.balance) {
            return Err(OperationError::invalid("malformed channel balance"));
        }
    }
    let deep_voice = speech.voice_low_db > -12.0;
    let rumbly_floor = floor.sub_db > -6.0;
    Ok(ToneProposal {
        lowcut: if deep_voice || !rumbly_floor { 80 } else { 120 },
        eq_high: ((-15.0 - speech.tilt_db) * 0.5)
            .round_ties_even()
            .clamp(-4.0, 4.0),
        mono: if speech.balance < 0.05 {
            Some(true)
        } else {
            None
        },
    })
}

/// A complete replacement EQ template, evaluated at unchanged input gain.
/// The separate low-cut switch is disabled because band one supplies the HPF.
/// This is OpenWave's tone heuristic, not a reconstruction of Elgato's tuning.
#[derive(Clone, Debug, PartialEq)]
pub struct Mk2EqProposal {
    pub equalizer: crate::hardware_eq::Equalizer,
    pub low_cut: bool,
    pub measured: MeasuredLevels,
    pub shelf_boost_limited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mk2EqReference {
    pub input: InputReference,
    pub equalizer: crate::hardware_eq::Equalizer,
    pub low_cut: bool,
}
impl Mk2EqReference {
    pub fn from_state(state: &crate::protocol::DeviceState) -> Result<Self> {
        let unavailable = || OperationError::invalid("Current MK.2 EQ settings are unavailable");
        let reference = Self {
            input: InputReference::from_state(state),
            equalizer: state.hardware_eq.ok_or_else(unavailable)?,
            low_cut: state.low_cut.ok_or_else(unavailable)?,
        };
        reference.validate()?;
        Ok(reference)
    }
    pub fn validate(self) -> Result<()> {
        if self.input.muted || self.input.gain_raw > 80 {
            return Err(OperationError::invalid(
                "Calibration requires an unmuted MK.2 input",
            ));
        }
        self.equalizer.validate_exact()
    }
}

pub fn propose_mk2_eq(floor: &Metrics, speech: &Metrics) -> Result<Mk2EqProposal> {
    use crate::hardware_eq::{self, Band, Filter};
    let (noise, quiet, loud) = analyze_levels(&floor.peaks_db, &speech.peaks_db, true)?;
    let tone = analyze_tone(floor, speech)?;
    if [floor, speech].into_iter().any(|m| {
        [m.sub_db, m.voice_low_db, m.tilt_db]
            .into_iter()
            .any(|v| v > 0.0)
    }) {
        return Err(OperationError::invalid(
            "Tone band energy cannot exceed total measured energy",
        ));
    }
    let peak = speech
        .peaks_db
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    if peak > -6.0 {
        return Err(OperationError::invalid(
            "Set microphone gain before configuring device EQ, then repeat calibration",
        ));
    }
    // Limit nominal shelf boost using observed peak reserve and hardware's
    // quarter-dB gain grid. This is not a bound on filtered waveform peaks:
    // filter transients and the physical device response still need validation.
    let shelf = tone.eq_high.min((-6.0 - peak).max(0.0));
    let shelf = (shelf * 4.0).floor() / 4.0;
    let neutral = Band {
        enabled: false,
        filter: Filter::Bell,
        gain_db: 0.0,
        frequency_hz: 1000.0,
        q: std::f64::consts::FRAC_1_SQRT_2,
    };
    let bands = [
        Band {
            enabled: true,
            filter: Filter::HighPass,
            frequency_hz: f64::from(tone.lowcut),
            ..neutral
        },
        Band {
            frequency_hz: 250.0,
            ..neutral
        },
        neutral,
        Band {
            enabled: shelf != 0.0,
            filter: Filter::HighShelf,
            frequency_hz: 4000.0,
            gain_db: shelf,
            ..neutral
        },
    ];
    // Return the device-representable Q, frequency and gain, so the review and
    // readback comparison refer to the same values the wire codec will send.
    let mut bytes = [0; 38];
    hardware_eq::set_enabled(&mut bytes, true);
    for (index, band) in bands.into_iter().enumerate() {
        band.write(&mut bytes, index)?;
    }
    let equalizer = hardware_eq::decode(&bytes)
        .ok_or_else(|| OperationError::invalid("Proposed EQ is not representable on MK.2"))?;
    Ok(Mk2EqProposal {
        equalizer,
        low_cut: false,
        measured: MeasuredLevels {
            floor_db: round_tenth(noise),
            quiet_voice_db: round_tenth(quiet),
            loud_voice_db: round_tenth(loud),
        },
        shelf_boost_limited: shelf < tone.eq_high,
    })
}

/// Preserve the original order statistic: index floor(n*p/100), capped at n-1.
/// In particular the 90th percentile of 300 values is element 270, not 269.
fn percentile(ordered: &[f64], pct: usize) -> f64 {
    ordered[(ordered.len() * pct / 100).min(ordered.len() - 1)]
}

// Round the exact binary input to decimal tenths with ties-to-even. Multiplying
// in f64 first can manufacture a tie (e.g. -56.95), unlike Python round(x, 1).
// Callers supply finite values in [-140, 0], so u128 suffices for the significand.
fn round_tenth(value: f64) -> f64 {
    if value == 0.0 {
        return value;
    }
    let bits = value.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32 - 1023 - 52;
    let significand = u128::from((bits & ((1_u64 << 52) - 1)) | (1_u64 << 52));
    let numerator = significand * 10;
    if exponent < -127 {
        return 0.0_f64.copysign(value);
    }
    let shift = (-exponent) as u32;
    let divisor = 1_u128 << shift;
    let integer = numerator / divisor;
    let remainder = numerator % divisor;
    let rounded = integer
        + u128::from(remainder > divisor / 2 || (remainder == divisor / 2 && integer % 2 == 1));
    (rounded as f64 / 10.0).copysign(value)
}

fn analyze_levels(
    floor_peaks_db: &[f64],
    speech_peaks_db: &[f64],
    require_usable_level: bool,
) -> Result<(f64, f64, f64)> {
    for peaks in [floor_peaks_db, speech_peaks_db] {
        if peaks.len() < MIN_WINDOWS {
            return Err(OperationError::invalid(
                "not enough audio was measured; repeat both recording phases",
            ));
        }
        if peaks
            .iter()
            .any(|peak| !peak.is_finite() || !(-140.0..=0.0).contains(peak))
        {
            return Err(OperationError::invalid(
                "malformed audio level measurements",
            ));
        }
    }
    if floor_peaks_db
        .iter()
        .chain(speech_peaks_db)
        .any(|peak| *peak >= -0.1)
    {
        return Err(clipping());
    }
    let mut floor_ordered = floor_peaks_db.to_vec();
    floor_ordered.sort_unstable_by(f64::total_cmp);
    let floor = percentile(&floor_ordered, 50);
    if floor > -25.0 {
        return Err(OperationError::invalid(
            "The noise floor is too high; reduce room noise or hardware gain and try again.",
        ));
    }
    let mut voiced: Vec<_> = speech_peaks_db
        .iter()
        .copied()
        .filter(|peak| *peak > floor + 10.0)
        .collect();
    if (voiced.len() as f64) < (MIN_WINDOWS as f64).max(speech_peaks_db.len() as f64 * 0.1) {
        return Err(OperationError::invalid(
            "Speech was not clearly above the noise floor; speak longer and closer to the microphone.",
        ));
    }
    voiced.sort_unstable_by(f64::total_cmp);
    let quiet_voice = percentile(&voiced, 10);
    let loud_voice = percentile(&voiced, 90);
    if require_usable_level && (loud_voice < -45.0 || quiet_voice < -58.0) {
        return Err(OperationError::invalid(
            "Speech is too quiet; move closer or increase hardware gain, then try again.",
        ));
    }
    if quiet_voice - floor < 18.0 {
        return Err(OperationError::invalid(
            "Speech is too close to the noise floor; reduce room noise or move closer.",
        ));
    }
    Ok((floor, quiet_voice, loud_voice))
}

pub fn analyze(floor_peaks_db: &[f64], speech_peaks_db: &[f64]) -> Result<Analysis> {
    let (floor, quiet_voice, loud_voice) = analyze_levels(floor_peaks_db, speech_peaks_db, true)?;
    let gate_thresh = (floor + 8.0).min(quiet_voice - 6.0).clamp(-70.0, -20.0);
    let validated = FxSettings {
        gate: true,
        gate_thresh: round_tenth(gate_thresh),
        comp: true,
        comp_thresh: round_tenth(loud_voice - 6.0),
        comp_ratio: 3.0,
        ..FxSettings::default()
    }
    .validated()?;
    Ok(Analysis {
        measured: MeasuredLevels {
            floor_db: round_tenth(floor),
            quiet_voice_db: round_tenth(quiet_voice),
            loud_voice_db: round_tenth(loud_voice),
        },
        fx: DynamicsProposal {
            gate: validated.gate,
            gate_thresh: validated.gate_thresh,
            comp: validated.comp,
            comp_thresh: validated.comp_thresh,
            comp_ratio: validated.comp_ratio,
        },
    })
}
