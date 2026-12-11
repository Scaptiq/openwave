use std::{fmt, time::Duration};

use crate::{
    model::{DeviceSetting, ErrorCode, OperationError, Result, UnitId},
    profiles::{ProfileId, profile_for_usb},
};

pub const BREQUEST_READ: u8 = 0x85;
pub const BREQUEST_WRITE: u8 = 0x05;
pub const RT_CLASS_IN: u8 = 0xa1;
pub const RT_CLASS_OUT: u8 = 0x21;
pub const TRANSFER_TIMEOUT: Duration = Duration::from_millis(1000);
pub const MAX_CONFIG_LEN: usize = 38;
pub const MAX_METER_LEN: usize = 10;
pub const MAX_INFO_LEN: usize = 117;
pub const DOCK_BLOCKS: [(&str, u16, usize); 3] =
    [("settings", 4, 38), ("headphones", 5, 2), ("monitor", 1, 6)];
/// Read-only documented blocks for the Wave XLR MK.2. The identity block is
/// included for firmware/serial diagnostics; writes remain limited to settings.
pub const WAVE_XLR_MK2_BLOCKS: [(&str, u16, usize); 4] = [
    ("identity", 0, 117),
    ("settings", 4, 38),
    ("headphones", 5, 2),
    ("monitor", 1, 6),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobMode {
    Gain,
    Headphones,
    MonitorMix,
    None,
}

impl fmt::Display for KnobMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Gain => "Gain",
            Self::Headphones => "Headphones",
            Self::MonitorMix => "Monitor mix",
            Self::None => "None",
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub api: String,
    pub firmware: String,
    pub serial: String,
}

/// Wave XLR MK.2 settings byte 2 (firmware 1.0.15+). Bytes 1–2 form one
/// 16-bit word in the vendor's field schema: limiter mode occupies bits 9–10
/// and gain lock bit 11. Earlier third-party notes placed these at `0x18` and
/// `0x04`; a physical unit turned its gain with `0x04` set and `0x08` clear.
const MK2_LIMITER_MODE_MASK: u8 = 0x06;
/// Limiter mode 0: the hardware Clipguard limiter is active.
const MK2_LIMITER_ENABLED: u8 = 0;
/// Limiter mode 2 (hard clip), written when Clipguard is turned off.
const MK2_LIMITER_HARDCLIP: u8 = 2 << 1;
const MK2_GAIN_LOCK: u8 = 0x08;
/// Routing block byte 1 (`mixer/mode`). Wave Link's "linear" option is the
/// inverse of this flag; the observed unit default is 1.
const MONITOR_MODE_LINEAR: u8 = 0;
const MONITOR_MODE_DEFAULT: u8 = 1;
/// Routing block byte 2 (`mixer_inputs/source_select`).
const MONITOR_SOURCE_POST_DSP: u8 = 1;
const MONITOR_SOURCE_POST_VST: u8 = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceState {
    /// Independent read-only telemetry; unavailable reads never invalidate controls.
    pub hardware_status: Option<crate::model::Observation<crate::hardware_status::Status>>,
    /// Hardware measurements are observations, never settings or scene state.
    pub hardware_meters: Option<crate::model::Observation<crate::hardware_meters::Meters>>,
    pub hardware_led: Option<crate::model::Observation<crate::hardware_led::LedBlock>>,
    /// Firmware-scoped observation of the existing USB capture selector; never a setting.
    pub usb_capture_tap: Option<crate::capture_tap::CaptureTap>,
    pub gain_raw: u16,
    pub muted: bool,
    pub hp_volume_db: f64,
    /// Headphone output mute; only vendor-block profiles expose it.
    pub headphone_muted: Option<bool>,
    /// Linear self-monitoring curve; only vendor-block profiles expose it.
    pub monitor_linear: Option<bool>,
    /// Direct monitoring includes the effects; vendor-block profiles only.
    pub monitor_effects: Option<bool>,
    pub phantom: Option<bool>,
    pub low_impedance: Option<bool>,
    pub low_cut: Option<bool>,
    pub expander: Option<bool>,
    pub voice_tune: Option<bool>,
    pub voice_tune_strength: Option<u16>,
    pub hardware_clipguard: Option<bool>,
    pub hardware_gain_lock: Option<bool>,
    pub hardware_dynamics: Option<crate::hardware_dsp::Dynamics>,
    pub hardware_eq: Option<crate::hardware_eq::Equalizer>,
    pub compressor: Option<bool>,
    pub monitor_mix: Option<u16>,
    pub knob_mode: KnobMode,
}

/// Owned production config. Only exact profile-length reads can construct it;
/// all setting changes retain the original reserved bytes. The runtime must
/// serialize read, patch and write as a single transaction on the captured unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigBuffer {
    mk2_limiter_layout: bool,
    profile: ProfileId,
    bytes: [u8; MAX_CONFIG_LEN],
    headphones: [u8; 2],
    monitor: [u8; 6],
}

impl ConfigBuffer {
    pub fn decode(profile: ProfileId, data: &[u8]) -> Result<Self> {
        let legacy = profile.profile().legacy.ok_or_else(|| {
            OperationError::new(
                ErrorCode::Unsupported,
                "Vendor-block config requires all three blocks",
            )
        })?;
        exact_length(data, legacy.config_len, "config")?;
        let mut bytes = [0; MAX_CONFIG_LEN];
        bytes[..data.len()].copy_from_slice(data);
        Ok(Self {
            profile,
            mk2_limiter_layout: false,
            bytes,
            headphones: [0; 2],
            monitor: [0; 6],
        })
    }

    pub fn decode_vendor(
        profile: ProfileId,
        settings: &[u8],
        headphones: &[u8],
        monitor: &[u8],
    ) -> Result<Self> {
        if profile.profile().legacy.is_some() {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Legacy config is not a vendor-block config",
            ));
        }
        exact_length(settings, 38, "settings")?;
        exact_length(headphones, 2, "headphones")?;
        exact_length(monitor, 6, "monitor")?;
        let mut config = Self {
            profile,
            mk2_limiter_layout: false,
            bytes: [0; MAX_CONFIG_LEN],
            headphones: [0; 2],
            monitor: [0; 6],
        };
        config.bytes.copy_from_slice(settings);
        config.headphones.copy_from_slice(headphones);
        config.monitor.copy_from_slice(monitor);
        Ok(config)
    }

    pub fn decode_dock(settings: &[u8], headphones: &[u8], monitor: &[u8]) -> Result<Self> {
        Self::decode_vendor(ProfileId::XlrDockMk2, settings, headphones, monitor)
    }

    /// Only the measured MK.2 firmware family enables the newer limiter layout.
    pub fn with_firmware(mut self, firmware: &str) -> Self {
        let version = firmware
            .split('.')
            .map(str::parse::<u8>)
            .collect::<std::result::Result<Vec<_>, _>>();
        self.mk2_limiter_layout = self.profile == ProfileId::WaveXlrMk2
            && version.is_ok_and(|v| v.len() == 3 && v[0] == 1 && (v[1], v[2]) >= (0, 15));
        self
    }

    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    pub fn as_bytes(&self) -> &[u8] {
        let length = self
            .profile
            .profile()
            .legacy
            .map_or(38, |legacy| legacy.config_len);
        &self.bytes[..length]
    }

    pub fn blocks(&self) -> impl Iterator<Item = (u16, &[u8])> {
        let legacy = self.profile.profile().legacy;
        [
            Some((legacy.map_or(4, |p| p.wvalue_config), self.as_bytes())),
            legacy.is_none().then_some((5, self.headphones.as_slice())),
            legacy.is_none().then_some((1, self.monitor.as_slice())),
        ]
        .into_iter()
        .flatten()
    }

    pub fn state(&self) -> DeviceState {
        let profile = self.profile.profile();
        let Some(p) = profile.legacy else {
            return DeviceState {
                hardware_status: None,
                hardware_meters: None,
                hardware_led: None,
                usb_capture_tap: self
                    .mk2_limiter_layout
                    .then(|| crate::capture_tap::decode(&self.monitor).ok())
                    .flatten(),
                gain_raw: u16::from(self.bytes[0]),
                muted: self.bytes[1] & 1 != 0,
                hp_volume_db: -f64::from(self.headphones[0]) / 4.0,
                headphone_muted: Some(self.headphones[1] & 1 != 0),
                monitor_linear: Some(self.monitor[1] == MONITOR_MODE_LINEAR),
                monitor_effects: Some(self.monitor[2] == MONITOR_SOURCE_POST_VST),
                phantom: Some(self.bytes[1] & 2 != 0),
                low_impedance: Some(self.headphones[1] & 2 != 0),
                low_cut: profile.has_low_cut().then(|| self.bytes[1] & 0x10 != 0),
                expander: profile.has_wave_fx().then(|| self.bytes[1] & 0x20 != 0),
                voice_tune: profile.has_wave_fx().then(|| self.bytes[1] & 0x40 != 0),
                voice_tune_strength: profile.has_wave_fx().then(|| u16::from(self.bytes[10])),
                hardware_clipguard: self
                    .mk2_limiter_layout
                    .then(|| self.bytes[2] & MK2_LIMITER_MODE_MASK == MK2_LIMITER_ENABLED),
                hardware_gain_lock: self.hardware_gain_lock(),
                hardware_eq: self
                    .mk2_limiter_layout
                    .then(|| crate::hardware_eq::decode(&self.bytes))
                    .flatten(),
                hardware_dynamics: self
                    .mk2_limiter_layout
                    .then(|| crate::hardware_dsp::decode(&self.bytes))
                    .flatten(),
                compressor: profile.has_wave_fx().then(|| self.bytes[1] & 0x80 != 0),
                monitor_mix: Some(u16::from(self.monitor[0])),
                knob_mode: KnobMode::None,
            };
        };
        let knob_mode = match self.bytes[p.off_vol_select] {
            2 => KnobMode::Headphones,
            3 if self.profile == ProfileId::Wave3 => KnobMode::MonitorMix,
            _ => KnobMode::Gain,
        };
        DeviceState {
            hardware_status: None,
            hardware_meters: None,
            hardware_led: None,
            usb_capture_tap: None,
            gain_raw: read_u16(&self.bytes, p.off_gain),
            muted: self.bytes[p.off_mute] != 0,
            hp_volume_db: f64::from(read_i16(&self.bytes, p.off_hp_vol))
                / f64::from(profile.hp_scale),
            headphone_muted: None,
            monitor_linear: None,
            monitor_effects: None,
            phantom: p.off_phantom.map(|offset| self.bytes[offset] != 0),
            low_impedance: p.off_low_z.map(|offset| self.bytes[offset] != 0),
            low_cut: None,
            expander: None,
            voice_tune: None,
            voice_tune_strength: None,
            hardware_clipguard: None,
            hardware_gain_lock: None,
            hardware_dynamics: None,
            hardware_eq: None,
            compressor: None,
            monitor_mix: p
                .off_monitor_mix
                .map(|offset| read_u16(&self.bytes, offset)),
            knob_mode,
        }
    }

    /// Refuses unsupported/nonfinite settings before changing any bytes.
    pub fn apply(&mut self, setting: DeviceSetting) -> Result<()> {
        let setting = validate_setting(self.profile, setting)?;
        if matches!(
            setting,
            DeviceSetting::HardwareLed(_)
                | DeviceSetting::CalibrationGain { .. }
                | DeviceSetting::CalibrationDynamics { .. }
                | DeviceSetting::CalibrationEq { .. }
        ) {
            return Err(OperationError::invalid(
                "This setting requires a separate verified device transaction",
            ));
        }
        let profile = self.profile.profile();
        let Some(p) = profile.legacy else {
            match setting {
                DeviceSetting::HardwareLed(_)
                | DeviceSetting::CalibrationGain { .. }
                | DeviceSetting::CalibrationDynamics { .. }
                | DeviceSetting::CalibrationEq { .. } => {
                    unreachable!("handled before config edits")
                }
                DeviceSetting::GainRaw(value) => self.bytes[0] = value as u8,
                DeviceSetting::AdjustGainIfUnlocked(delta) => {
                    if self.hardware_gain_lock() != Some(false) {
                        return Err(OperationError::new(
                            ErrorCode::DeviceGainLocked,
                            "Device gain lock is on or unknown",
                        ));
                    }
                    let gain = u16::from(self.bytes[0]);
                    if gain > profile.gain_max {
                        return Err(OperationError::invalid(
                            "Observed microphone gain is outside its supported range",
                        ));
                    }
                    self.bytes[0] =
                        (i32::from(gain) + delta).clamp(0, i32::from(profile.gain_max)) as u8;
                }
                DeviceSetting::Mute(value) => {
                    self.bytes[1] = (self.bytes[1] & !1) | u8::from(value);
                }
                DeviceSetting::Phantom(value) => {
                    self.bytes[1] = (self.bytes[1] & !2) | (u8::from(value) << 1);
                }
                DeviceSetting::HeadphoneDb(db) => {
                    self.headphones[0] = (-db * 4.0).round_ties_even() as u8;
                }
                DeviceSetting::HeadphoneMute(value) => {
                    self.headphones[1] = (self.headphones[1] & !1) | u8::from(value);
                }
                DeviceSetting::MonitorLinear(linear) => {
                    self.monitor[1] = if linear {
                        MONITOR_MODE_LINEAR
                    } else {
                        MONITOR_MODE_DEFAULT
                    };
                }
                DeviceSetting::MonitorEffects(effects) => {
                    self.monitor[2] = if effects {
                        MONITOR_SOURCE_POST_VST
                    } else {
                        MONITOR_SOURCE_POST_DSP
                    };
                }
                DeviceSetting::LowImpedance(value) => {
                    self.headphones[1] = (self.headphones[1] & !2) | (u8::from(value) << 1);
                }
                DeviceSetting::LowCut(value) => {
                    self.bytes[1] = (self.bytes[1] & !0x10) | (u8::from(value) << 4);
                }
                DeviceSetting::Expander(value) => {
                    self.bytes[1] = (self.bytes[1] & !0x20) | (u8::from(value) << 5);
                }
                DeviceSetting::VoiceTune(value) => {
                    self.bytes[1] = (self.bytes[1] & !0x40) | (u8::from(value) << 6);
                }
                DeviceSetting::VoiceTuneStrength(value) => self.bytes[10] = value as u8,
                DeviceSetting::HardwareEqEnabled(_) | DeviceSetting::HardwareEqBand(_, _) => {
                    if !self.mk2_limiter_layout || crate::hardware_eq::decode(&self.bytes).is_none()
                    {
                        return Err(OperationError::new(
                            ErrorCode::Unsupported,
                            "Unknown MK.2 EQ layout or firmware",
                        ));
                    }
                    match setting {
                        DeviceSetting::HardwareEqEnabled(enabled) => {
                            crate::hardware_eq::set_enabled(&mut self.bytes, enabled)
                        }
                        DeviceSetting::HardwareEqBand(index, band) => {
                            band.write(&mut self.bytes, usize::from(index))?
                        }
                        _ => unreachable!(),
                    }
                }
                DeviceSetting::HardwareDsp(parameter, value) => {
                    if !self.mk2_limiter_layout
                        || crate::hardware_dsp::decode(&self.bytes).is_none()
                    {
                        return Err(OperationError::new(
                            ErrorCode::Unsupported,
                            "Unknown MK.2 dynamics layout or firmware",
                        ));
                    }
                    parameter.write(&mut self.bytes, value)?;
                }
                DeviceSetting::HardwareClipGuard(value) => {
                    if !self.mk2_limiter_layout {
                        return Err(OperationError::new(
                            ErrorCode::Unsupported,
                            "Hardware Clipguard requires verified MK.2 firmware 1.0.15 or newer in the 1.x family",
                        ));
                    }
                    let mode = if value {
                        MK2_LIMITER_ENABLED
                    } else {
                        MK2_LIMITER_HARDCLIP
                    };
                    self.bytes[2] = (self.bytes[2] & !MK2_LIMITER_MODE_MASK) | mode;
                }
                DeviceSetting::HardwareGainLock(value) => {
                    if !self.mk2_limiter_layout {
                        return Err(OperationError::new(
                            ErrorCode::Unsupported,
                            "Device gain lock requires verified MK.2 firmware 1.0.15 or newer in the 1.x family",
                        ));
                    }
                    self.bytes[2] =
                        (self.bytes[2] & !MK2_GAIN_LOCK) | if value { MK2_GAIN_LOCK } else { 0 };
                }
                DeviceSetting::Compressor(value) => {
                    self.bytes[1] = (self.bytes[1] & !0x80) | (u8::from(value) << 7);
                }
                DeviceSetting::MonitorMix(value) => self.monitor[0] = value as u8,
            }
            return Ok(());
        };
        match setting {
            DeviceSetting::HardwareLed(_)
            | DeviceSetting::CalibrationGain { .. }
            | DeviceSetting::CalibrationDynamics { .. }
            | DeviceSetting::CalibrationEq { .. } => {
                unreachable!("handled before config edits")
            }
            DeviceSetting::GainRaw(value) => self.put_u16(p.off_gain, value),
            DeviceSetting::Mute(value) => self.bytes[p.off_mute] = u8::from(value),
            DeviceSetting::HeadphoneDb(db) => {
                // Truncate toward zero, matching the firmware setter's int().
                let raw = (db * f64::from(profile.hp_scale)) as i16;
                self.bytes[p.off_hp_vol..p.off_hp_vol + 2].copy_from_slice(&raw.to_le_bytes());
            }
            DeviceSetting::Phantom(value) => {
                self.bytes[p.off_phantom.expect("validated capability")] = u8::from(value)
            }
            DeviceSetting::LowImpedance(value) => {
                self.bytes[p.off_low_z.expect("validated capability")] = u8::from(value)
            }
            DeviceSetting::MonitorMix(value) => {
                self.put_u16(p.off_monitor_mix.expect("validated capability"), value)
            }
            DeviceSetting::LowCut(_) => unreachable!("legacy profiles have no hardware low cut"),
            DeviceSetting::HeadphoneMute(_)
            | DeviceSetting::MonitorLinear(_)
            | DeviceSetting::MonitorEffects(_) => {
                unreachable!("legacy profiles have no headphone mute or routing block")
            }
            DeviceSetting::Expander(_)
            | DeviceSetting::AdjustGainIfUnlocked(_)
            | DeviceSetting::VoiceTune(_)
            | DeviceSetting::VoiceTuneStrength(_)
            | DeviceSetting::HardwareClipGuard(_)
            | DeviceSetting::HardwareGainLock(_)
            | DeviceSetting::HardwareDsp(_, _)
            | DeviceSetting::HardwareEqEnabled(_)
            | DeviceSetting::HardwareEqBand(_, _)
            | DeviceSetting::Compressor(_) => {
                unreachable!("legacy profiles have no Wave FX controls")
            }
        }
        Ok(())
    }

    fn put_u16(&mut self, offset: usize, value: u16) {
        self.bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn hardware_gain_lock(&self) -> Option<bool> {
        self.mk2_limiter_layout
            .then(|| self.bytes[2] & MK2_GAIN_LOCK != 0)
    }
}

/// Queue admission and the final backend patch use the same capability checks.
/// Read observations are not clamped; requested writes are profile-bounded.
pub fn validate_setting(profile: ProfileId, setting: DeviceSetting) -> Result<DeviceSetting> {
    let p = profile.profile();
    let unsupported = |feature: &str| {
        OperationError::new(
            ErrorCode::Unsupported,
            format!("{} does not support {feature}", p.display_name),
        )
    };
    Ok(match setting {
        DeviceSetting::CalibrationEq {
            reference,
            equalizer,
            ..
        } => {
            if profile != ProfileId::WaveXlrMk2 {
                return Err(unsupported("calibration EQ"));
            }
            reference.validate()?;
            equalizer.validate_exact()?;
            setting
        }
        DeviceSetting::CalibrationDynamics {
            reference,
            settings,
        } => {
            if profile != ProfileId::WaveXlrMk2 {
                return Err(unsupported("calibration dynamics"));
            }
            reference.validate()?;
            settings.validate()?;
            setting
        }
        DeviceSetting::CalibrationGain { reference, gain_db } => {
            if profile != ProfileId::WaveXlrMk2 {
                return Err(unsupported("calibration gain"));
            }
            if gain_db > 80 || reference.gain_raw > 80 || reference.muted {
                return Err(OperationError::invalid(
                    "Calibration requires an unmuted MK.2 input and gain in 0..80 dB",
                ));
            }
            setting
        }
        DeviceSetting::HardwareLed(change) => {
            if profile != ProfileId::WaveXlrMk2 {
                return Err(unsupported("hardware LEDs"));
            }
            change.validate()?;
            DeviceSetting::HardwareLed(change)
        }
        DeviceSetting::GainRaw(value) => DeviceSetting::GainRaw(value.min(p.gain_max)),
        DeviceSetting::AdjustGainIfUnlocked(delta) => {
            if profile != ProfileId::WaveXlrMk2 {
                return Err(unsupported("external microphone gain control"));
            }
            let max_db = i32::from(p.gain_max);
            if !(-max_db..=max_db).contains(&delta) {
                return Err(OperationError::invalid(
                    "Microphone gain delta exceeds its supported range",
                ));
            }
            setting
        }
        DeviceSetting::HeadphoneDb(db) => {
            if !db.is_finite() {
                return Err(OperationError::invalid("Headphone volume must be finite"));
            }
            DeviceSetting::HeadphoneDb(db.clamp(p.hp_min_db(), 0.0))
        }
        DeviceSetting::Phantom(_) if !p.has_phantom() => return Err(unsupported("phantom power")),
        DeviceSetting::LowImpedance(_) if !p.has_low_z() => {
            return Err(unsupported("low impedance mode"));
        }
        DeviceSetting::HeadphoneMute(_) if p.legacy.is_some() => {
            return Err(unsupported("headphone mute"));
        }
        DeviceSetting::MonitorLinear(_) | DeviceSetting::MonitorEffects(_)
            if p.legacy.is_some() =>
        {
            return Err(unsupported("monitoring options"));
        }
        DeviceSetting::LowCut(_) if !p.has_low_cut() => return Err(unsupported("low cut")),
        DeviceSetting::Expander(_) if !p.has_wave_fx() => return Err(unsupported("expander")),
        DeviceSetting::VoiceTune(_) if !p.has_wave_fx() => return Err(unsupported("voice tune")),
        DeviceSetting::HardwareDsp(_, _) if !p.has_wave_fx() => {
            return Err(unsupported("hardware dynamics"));
        }
        DeviceSetting::HardwareEqEnabled(_) | DeviceSetting::HardwareEqBand(_, _)
            if !p.has_wave_fx() =>
        {
            return Err(unsupported("hardware EQ"));
        }
        DeviceSetting::HardwareEqBand(index, band) => {
            if index >= 4 {
                return Err(OperationError::invalid("EQ band index must be below four"));
            }
            band.validate()?;
            DeviceSetting::HardwareEqBand(index, band)
        }
        DeviceSetting::HardwareDsp(parameter, value) => {
            DeviceSetting::HardwareDsp(parameter, parameter.normalize(value)?)
        }
        DeviceSetting::HardwareClipGuard(_) if !p.has_wave_fx() => {
            return Err(unsupported("hardware Clipguard"));
        }
        DeviceSetting::HardwareGainLock(_) if profile != ProfileId::WaveXlrMk2 => {
            return Err(unsupported("device gain lock"));
        }
        DeviceSetting::VoiceTuneStrength(_) if !p.has_wave_fx() => {
            return Err(unsupported("voice tune strength"));
        }
        DeviceSetting::VoiceTuneStrength(value) => DeviceSetting::VoiceTuneStrength(value.min(100)),
        DeviceSetting::Compressor(_) if !p.has_wave_fx() => return Err(unsupported("compressor")),
        DeviceSetting::MonitorMix(_) if !p.has_monitor_mix() => {
            return Err(unsupported("monitor mix"));
        }
        DeviceSetting::MonitorMix(value) => DeviceSetting::MonitorMix(value.min(p.mix_max)),
        value => value,
    })
}

pub fn decode_device_info(profile: ProfileId, data: &[u8]) -> Result<DeviceInfo> {
    let p = profile.profile().legacy.ok_or_else(|| {
        OperationError::new(
            ErrorCode::Unsupported,
            "Dock has no known device-info block",
        )
    })?;
    exact_length(data, p.devinfo_len, "device info")?;
    let serial_bytes = &data[p.devinfo_serial.0..p.devinfo_serial.1];
    let serial_end = serial_bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |i| i + 1);
    // ASCII replacement is per byte, not UTF-8 lossiness; retain embedded NULs.
    let serial = serial_bytes[..serial_end]
        .iter()
        .map(|byte| {
            if byte.is_ascii() {
                char::from(*byte)
            } else {
                '\u{fffd}'
            }
        })
        .collect();
    Ok(DeviceInfo {
        api: format!("{}.{}", data[p.devinfo_api[0]], data[p.devinfo_api[1]]),
        firmware: format!(
            "{}.{}.{}",
            data[p.devinfo_fw[0]], data[p.devinfo_fw[1]], data[p.devinfo_fw[2]]
        ),
        serial,
    })
}

/// The Wave XLR MK.2 identity block is a 117-byte vendor block. Its firmware
/// is stored as major/minor/patch at 5..8 and its serial begins at byte 35.
/// The remaining identity payload is intentionally preserved as opaque.
pub fn decode_wave_xlr_mk2_info(data: &[u8]) -> Result<DeviceInfo> {
    exact_length(data, 117, "Wave XLR MK.2 identity")?;
    let serial_bytes = &data[35..53];
    let serial_end = serial_bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |i| i + 1);
    let serial = serial_bytes[..serial_end]
        .iter()
        .map(|byte| {
            if byte.is_ascii() {
                char::from(*byte)
            } else {
                '\u{fffd}'
            }
        })
        .collect();
    Ok(DeviceInfo {
        api: "Unavailable".into(),
        firmware: format!("{}.{}.{}", data[5], data[6], data[7]),
        serial,
    })
}

/// Vendor meters are raw unsigned little-endian levels, not PCM samples or dB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeterLevels {
    pub left: u32,
    pub right: u32,
}

pub fn decode_meters(profile: ProfileId, data: &[u8]) -> Result<MeterLevels> {
    let legacy = profile.profile().legacy.ok_or_else(|| {
        OperationError::new(ErrorCode::Unsupported, "Dock has no known meter block")
    })?;
    exact_length(data, legacy.meter_len, "meter")?;
    Ok(MeterLevels {
        left: u32::from_le_bytes([data[0], data[1], data[2], data[3]]),
        right: u32::from_le_bytes([data[4], data[5], data[6], data[7]]),
    })
}

fn exact_length(data: &[u8], expected: usize, block: &str) -> Result<()> {
    if data.len() == expected {
        Ok(())
    } else {
        Err(OperationError::invalid(format!(
            "Invalid {block} block length: {} bytes, expected {expected}",
            data.len()
        )))
    }
}

fn read_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}
fn read_i16(data: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([data[offset], data[offset + 1]])
}

pub fn gain_raw_to_db(profile: ProfileId, raw: u16) -> f64 {
    f64::from(raw) / f64::from(profile.profile().gain_scale)
}

pub fn fw_gain_to_alsa(profile: ProfileId, raw: u16) -> i32 {
    (gain_raw_to_db(profile, raw) / 0.5).round_ties_even() as i32
}

pub fn fw_hp_to_alsa(profile: ProfileId, raw: i16) -> i32 {
    let db = f64::from(raw) / f64::from(profile.profile().hp_scale);
    (db / 0.5 + 120.0).round_ties_even().clamp(0.0, 120.0) as i32
}

pub fn alsa_hp_to_fw(profile: ProfileId, value: i32) -> i16 {
    let db = ((f64::from(value) - 120.0) * 0.5).clamp(-128.0, 0.0);
    (db * f64::from(profile.profile().hp_scale)) as i16
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbIdentity {
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub address: u8,
}

/// Keeps same-model duplicates and deterministic bus/address enumeration order.
pub fn supported_devices(
    devices: impl IntoIterator<Item = UsbIdentity>,
) -> Vec<(ProfileId, u8, u8)> {
    let mut found: Vec<_> = devices
        .into_iter()
        .filter_map(|device| {
            profile_for_usb(device.vid, device.pid).map(|p| (p.id, device.bus, device.address))
        })
        .collect();
    found.sort_by_key(|(_, bus, address)| (*bus, *address));
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlsaCardIdentity {
    pub card: u32,
    pub usb: UsbIdentity,
}

impl AlsaCardIdentity {
    /// Parse /proc/asound/cardN/{usbid,usbbus}; there is no name-only fallback.
    pub fn parse(card: u32, usbid: &str, usbbus: &str) -> Result<Self> {
        let (vid, pid) = Self::parse_usb_id(usbid)?;
        let bus = usbbus.trim();
        let bad = || OperationError::new(ErrorCode::Identity, "Malformed ALSA USB identity");
        let (bus, address) = bus.split_once('/').ok_or_else(bad)?;
        if bus.len() != 3
            || address.len() != 3
            || !bus
                .bytes()
                .chain(address.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(bad());
        }
        Ok(Self {
            card,
            usb: UsbIdentity {
                vid,
                pid,
                bus: bus.parse().map_err(|_| bad())?,
                address: address.parse().map_err(|_| bad())?,
            },
        })
    }

    /// Identify unrelated USB products before requiring their bus metadata.
    pub fn parse_usb_id(usbid: &str) -> Result<(u16, u16)> {
        let bad = || OperationError::new(ErrorCode::Identity, "Malformed ALSA USB identity");
        let (vid, pid) = usbid.trim().split_once(':').ok_or_else(bad)?;
        if vid.len() != 4
            || pid.len() != 4
            || !vid
                .bytes()
                .chain(pid.bytes())
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        Ok((
            u16::from_str_radix(vid, 16).map_err(|_| bad())?,
            u16::from_str_radix(pid, 16).map_err(|_| bad())?,
        ))
    }
}

pub fn card_for_unit(unit: UnitId, cards: &[AlsaCardIdentity]) -> Option<u32> {
    let p = unit.profile.profile();
    let wanted = UsbIdentity {
        vid: p.vid,
        pid: p.pid,
        bus: unit.bus,
        address: unit.address,
    };
    let mut matches = cards.iter().filter(|card| card.usb == wanted);
    let matched = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(matched.card)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ConnectedIdentity<'a> {
    pub unit: UnitId,
    pub serial: &'a str,
    pub connected: bool,
}

/// Accepts bare firmware serial or the entire model-qualified udev ID_SERIAL.
/// Card indices, serial suffixes and missing/ambiguous serials never select USB.
pub fn device_for_capture(serial: &str, devices: &[ConnectedIdentity<'_>]) -> Option<UnitId> {
    if serial.is_empty() {
        return None;
    }
    let mut matched = None;
    for device in devices {
        if !device.connected || device.serial.is_empty() {
            continue;
        }
        let prefix = device.unit.profile.profile().capture_serial_prefix;
        if serial != device.serial && serial.strip_prefix(prefix) != Some(device.serial) {
            continue;
        }
        if matched.is_some() {
            return None;
        }
        matched = Some(device.unit);
    }
    matched
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlsaRange {
    pub min: i32,
    pub max: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlsaControl {
    pub numid: u32,
    pub range: Option<AlsaRange>,
}

impl AlsaControl {
    pub fn clamp(&self, value: i32) -> Result<i32> {
        let range = self
            .range
            .ok_or_else(|| OperationError::unavailable("ALSA control range unavailable"))?;
        if range.min > range.max {
            return Err(OperationError::invalid("Invalid ALSA control range"));
        }
        Ok(value.clamp(range.min, range.max))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlsaControls {
    pub mute: Option<AlsaControl>,
    pub gain: Option<AlsaControl>,
    pub hp_volume: Option<AlsaControl>,
}

/// Discover roles by their existing driver name suffix and MIXER interface.
/// Absent/malformed roles stay absent; missing ranges never acquire defaults.
pub fn parse_alsa_controls(contents: &str) -> AlsaControls {
    let mut result = AlsaControls::default();
    let mut current = None;
    for line in contents.lines().map(str::trim) {
        if line.starts_with("numid=") {
            current = parse_control_header(line);
            continue;
        }
        let Some((numid, name)) = current else {
            continue;
        };
        let Some(metadata) = line.strip_prefix("; type=") else {
            continue;
        };
        let kind = metadata.split(',').next().unwrap_or("");
        let target = if name.ends_with("Capture Switch") && kind == "BOOLEAN" {
            &mut result.mute
        } else if name.ends_with("Capture Volume") && kind == "INTEGER" {
            &mut result.gain
        } else if name.ends_with("Playback Volume") && kind == "INTEGER" {
            &mut result.hp_volume
        } else {
            continue;
        };
        if target.is_some() {
            continue;
        }
        let range = metadata_number(metadata, "min")
            .zip(metadata_number(metadata, "max"))
            .filter(|(min, max)| min <= max)
            .map(|(min, max)| AlsaRange { min, max });
        *target = Some(AlsaControl { numid, range });
    }
    result
}

fn parse_control_header(line: &str) -> Option<(u32, &str)> {
    let line = line.strip_prefix("numid=")?;
    let (numid, line) = line.split_once(",iface=MIXER,name='")?;
    let numid = numid.parse().ok().filter(|numid| *numid != 0)?;
    let end = line.rfind('\'')?;
    Some((numid, &line[..end]))
}

fn metadata_number(metadata: &str, key: &str) -> Option<i32> {
    metadata.split(',').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        if name == key {
            value.parse().ok()
        } else {
            None
        }
    })
}

fn alsa_value(output: &str) -> Option<&str> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(": values="))
}

pub fn parse_alsa_mute(output: &str) -> Option<bool> {
    match alsa_value(output)? {
        "off" => Some(true),
        "on" => Some(false),
        _ => None,
    }
}

pub fn parse_alsa_volume(output: &str) -> Option<i32> {
    alsa_value(output)?.parse().ok()
}
