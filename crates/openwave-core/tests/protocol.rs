use openwave_core::{
    model::{DeviceSetting, ErrorCode},
    profiles::ProfileId,
    protocol::{
        ConfigBuffer, KnobMode, MeterLevels, WAVE_XLR_MK2_BLOCKS, decode_device_info,
        decode_meters, decode_wave_xlr_mk2_info, validate_setting,
    },
};

#[test]
fn production_blocks_require_exact_model_lengths() {
    for (profile, config, meter, info) in [
        (ProfileId::WaveXlr, 34, 10, 51),
        (ProfileId::Wave3, 16, 8, 64),
    ] {
        for length in 0..=65 {
            let bytes = vec![0; length];
            assert_eq!(
                ConfigBuffer::decode(profile, &bytes).is_ok(),
                length == config
            );
            assert_eq!(decode_meters(profile, &bytes).is_ok(), length == meter);
            assert_eq!(decode_device_info(profile, &bytes).is_ok(), length == info);
        }
    }
}

#[test]
fn mk2_usb_capture_observation_is_firmware_scoped_and_not_changed_by_monitor_edits() {
    use openwave_core::capture_tap::{self, CaptureTap};
    for profile in [ProfileId::WaveXlrMk2, ProfileId::XlrDockMk2] {
        for firmware in ["", "1.0.14", "1.0.15", "1.1.0", "2.0.0"] {
            for selector in 0..=u8::MAX {
                let mut monitor = [0xa5; 6];
                monitor[0] = 100;
                monitor[4] = selector;
                let mut config = ConfigBuffer::decode_vendor(profile, &[0; 38], &[0; 2], &monitor)
                    .unwrap()
                    .with_firmware(firmware);
                let expected =
                    if profile == ProfileId::WaveXlrMk2 && matches!(firmware, "1.0.15" | "1.1.0") {
                        Some(capture_tap::decode(&monitor).unwrap())
                    } else {
                        None
                    };
                assert_eq!(config.state().usb_capture_tap, expected);
                config.apply(DeviceSetting::MonitorMix(42)).unwrap();
                assert_eq!(config.state().usb_capture_tap, expected);
                monitor[0] = 42;
                assert_eq!(
                    config.blocks().find(|(block, _)| *block == 1).unwrap().1,
                    monitor
                );
            }
        }
    }
    assert_eq!(CaptureTap::Unknown.to_string(), "Unknown (selector 3)");
    assert_eq!(
        ConfigBuffer::decode(ProfileId::WaveXlr, &[0; 34])
            .unwrap()
            .with_firmware("1.0.15")
            .state()
            .usb_capture_tap,
        None
    );
}

#[test]
fn xlr_patches_preserve_every_reserved_byte_and_decode_signed_headphones() {
    for profile in [ProfileId::WaveXlr] {
        let original = [0xa5; 34];
        let mut block = ConfigBuffer::decode(profile, &original).unwrap();
        block.apply(DeviceSetting::GainRaw(u16::MAX)).unwrap();
        block.apply(DeviceSetting::Mute(false)).unwrap();
        block.apply(DeviceSetting::HeadphoneDb(-12.75)).unwrap();
        block.apply(DeviceSetting::Phantom(true)).unwrap();
        block.apply(DeviceSetting::LowImpedance(false)).unwrap();
        let mut expected = original;
        expected[0..2].copy_from_slice(&0x5000_u16.to_le_bytes());
        expected[4] = 0;
        expected[6] = 1;
        expected[9..11].copy_from_slice(&(-3264_i16).to_le_bytes());
        expected[33] = 0;
        assert_eq!(block.as_bytes(), expected);
        assert_eq!(
            block.blocks().collect::<Vec<_>>(),
            vec![(0, expected.as_slice())]
        );
        let state = block.state();
        assert_eq!(state.gain_raw, 0x5000);
        assert_eq!(state.hp_volume_db, -12.75);
        assert!(!state.muted);
        assert_eq!(state.phantom, Some(true));
        assert_eq!(state.low_impedance, Some(false));
        assert_eq!(state.monitor_mix, None);
    }
}

#[test]
fn wave3_patches_use_its_own_bounds_and_capabilities() {
    let mut bytes = [0x55; 16];
    bytes[12] = 3;
    let mut block = ConfigBuffer::decode(ProfileId::Wave3, &bytes).unwrap();
    block.apply(DeviceSetting::GainRaw(0x5000)).unwrap();
    block.apply(DeviceSetting::MonitorMix(u16::MAX)).unwrap();
    block.apply(DeviceSetting::HeadphoneDb(-200.0)).unwrap();
    let mut expected = bytes;
    expected[0..2].copy_from_slice(&0x2800_u16.to_le_bytes());
    expected[7..9].copy_from_slice(&i16::MIN.to_le_bytes());
    expected[10..12].copy_from_slice(&0x6400_u16.to_le_bytes());
    assert_eq!(block.as_bytes(), expected);
    let state = block.state();
    assert_eq!(state.gain_raw, 0x2800);
    assert_eq!(state.hp_volume_db, -128.0);
    assert_eq!(state.monitor_mix, Some(0x6400));
    assert_eq!(state.phantom, None);
    assert_eq!(state.low_impedance, None);
    assert_eq!(state.knob_mode, KnobMode::MonitorMix);
    block.apply(DeviceSetting::HeadphoneDb(10.0)).unwrap();
    assert_eq!(block.state().hp_volume_db, 0.0);
    block.apply(DeviceSetting::HeadphoneDb(-0.001)).unwrap();
    assert_eq!(block.state().hp_volume_db, 0.0); // integer conversion truncates, not rounds
}

#[test]
fn refused_settings_leave_config_unchanged_and_fail_queue_admission() {
    for (profile, setting) in [
        (ProfileId::Wave3, DeviceSetting::Phantom(true)),
        (ProfileId::Wave3, DeviceSetting::LowImpedance(true)),
        (ProfileId::Wave3, DeviceSetting::Expander(true)),
        (ProfileId::Wave3, DeviceSetting::VoiceTune(true)),
        (ProfileId::Wave3, DeviceSetting::Compressor(true)),
        (ProfileId::WaveXlr, DeviceSetting::MonitorMix(100)),
    ] {
        let bytes = vec![0x6a; profile.profile().legacy.unwrap().config_len];
        let mut block = ConfigBuffer::decode(profile, &bytes).unwrap();
        assert_eq!(
            validate_setting(profile, setting).unwrap_err().code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            block.apply(setting).unwrap_err().code,
            ErrorCode::Unsupported
        );
        assert_eq!(block.as_bytes(), bytes);
    }
    let mut block = ConfigBuffer::decode(ProfileId::Wave3, &[0x23; 16]).unwrap();
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            block
                .apply(DeviceSetting::HeadphoneDb(value))
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
        assert_eq!(block.as_bytes(), [0x23; 16]);
    }
}

#[test]
fn observed_out_of_range_values_are_not_rewritten_or_clamped() {
    let mut bytes = [0; 16];
    bytes[0..2].copy_from_slice(&u16::MAX.to_le_bytes());
    bytes[4] = 2;
    bytes[7..9].copy_from_slice(&256_i16.to_le_bytes());
    bytes[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
    let block = ConfigBuffer::decode(ProfileId::Wave3, &bytes).unwrap();
    let state = block.state();
    assert_eq!(state.gain_raw, u16::MAX);
    assert_eq!(state.hp_volume_db, 1.0);
    assert_eq!(state.monitor_mix, Some(u16::MAX));
    assert!(state.muted);
    assert_eq!(block.as_bytes(), bytes);
}

#[test]
fn knob_modes_follow_profile_specific_mapping_and_unknown_means_gain() {
    for (profile, length, offset) in [(ProfileId::WaveXlr, 34, 14), (ProfileId::Wave3, 16, 12)] {
        for (raw, expected) in [
            (0, KnobMode::Gain),
            (1, KnobMode::Gain),
            (2, KnobMode::Headphones),
            (
                3,
                if profile == ProfileId::Wave3 {
                    KnobMode::MonitorMix
                } else {
                    KnobMode::Gain
                },
            ),
            (255, KnobMode::Gain),
        ] {
            let mut bytes = vec![0; length];
            bytes[offset] = raw;
            assert_eq!(
                ConfigBuffer::decode(profile, &bytes)
                    .unwrap()
                    .state()
                    .knob_mode,
                expected
            );
        }
    }
}

#[test]
fn info_uses_model_offsets_and_ascii_replacement_without_trimming_content() {
    for (profile, length, fw, serial) in [
        (ProfileId::WaveXlr, 51, 6, 27),
        (ProfileId::Wave3, 64, 21, 36),
    ] {
        let mut bytes = vec![0; length];
        bytes[0..2].copy_from_slice(&[1, 2]);
        bytes[fw..fw + 3].copy_from_slice(&[3, 4, 5]);
        bytes[serial..serial + 8].copy_from_slice(&[b' ', b'A', 0, 0xc3, 0xa9, b'Z', b' ', 0]);
        let info = decode_device_info(profile, &bytes).unwrap();
        assert_eq!(info.api, "1.2");
        assert_eq!(info.firmware, "3.4.5");
        assert_eq!(info.serial, " A\0\u{fffd}\u{fffd}Z ");
    }
}

#[test]
fn wave_xlr_mk2_identity_exposes_only_documented_fields() {
    let mut identity = [0; 117];
    identity[5..8].copy_from_slice(&[1, 0, 15]);
    identity[35..42].copy_from_slice(b"MK2-123");
    let info = decode_wave_xlr_mk2_info(&identity).unwrap();
    assert_eq!(info.api, "Unavailable");
    assert_eq!(info.firmware, "1.0.15");
    assert_eq!(info.serial, "MK2-123");
    assert!(decode_wave_xlr_mk2_info(&identity[..116]).is_err());
}

#[test]
fn wave_xlr_mk2_diagnostics_allow_only_documented_blocks() {
    assert_eq!(
        WAVE_XLR_MK2_BLOCKS,
        [
            ("identity", 0, 117),
            ("settings", 4, 38),
            ("headphones", 5, 2),
            ("monitor", 1, 6),
        ]
    );
}

#[test]
fn vendor_meters_decode_unsigned_words_and_ignore_reserved_tail() {
    for (profile, length) in [(ProfileId::WaveXlr, 10), (ProfileId::Wave3, 8)] {
        let mut bytes = vec![0xaa; length];
        bytes[0..4].copy_from_slice(&0x8000_0001_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&0xfedc_ba98_u32.to_le_bytes());
        assert_eq!(
            decode_meters(profile, &bytes).unwrap(),
            MeterLevels {
                left: 0x8000_0001,
                right: 0xfedc_ba98
            }
        );
    }
}

#[test]
fn dock_requires_all_exact_blocks_and_refuses_legacy_decoders() {
    for length in 0..=39 {
        let bytes = vec![0; length];
        assert_eq!(
            ConfigBuffer::decode_dock(&bytes, &[0; 2], &[0; 6]).is_ok(),
            length == 38
        );
        assert_eq!(
            ConfigBuffer::decode_dock(&[0; 38], &bytes, &[0; 6]).is_ok(),
            length == 2
        );
        assert_eq!(
            ConfigBuffer::decode_dock(&[0; 38], &[0; 2], &bytes).is_ok(),
            length == 6
        );
        assert_eq!(
            ConfigBuffer::decode(ProfileId::XlrDockMk2, &bytes)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            decode_device_info(ProfileId::XlrDockMk2, &bytes)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            decode_meters(ProfileId::XlrDockMk2, &bytes)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
    }
}

#[test]
fn wave_xlr_mk2_uses_the_vendor_blocks_not_the_legacy_xlr_layout() {
    let mut settings = [0; 38];
    settings[0] = 40;
    settings[1] = 2;
    let mut config =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &settings, &[48, 0], &[100; 6]).unwrap();
    assert_eq!(config.state().gain_raw, 40);
    assert_eq!(config.state().phantom, Some(true));
    assert_eq!(config.state().low_cut, Some(false));
    config.apply(DeviceSetting::LowCut(true)).unwrap();
    assert_eq!(config.state().low_cut, Some(true));
    assert_eq!(config.as_bytes()[1] & 0x10, 0x10);
    config.apply(DeviceSetting::Expander(true)).unwrap();
    config.apply(DeviceSetting::VoiceTune(true)).unwrap();
    config.apply(DeviceSetting::Compressor(true)).unwrap();
    assert_eq!(config.state().expander, Some(true));
    assert_eq!(config.state().voice_tune, Some(true));
    assert_eq!(config.state().compressor, Some(true));
    assert_eq!(config.as_bytes()[1] & 0xf0, 0xf0);
    config.apply(DeviceSetting::MonitorMix(150)).unwrap();
    assert_eq!(config.state().monitor_mix, Some(150));
    assert!(ConfigBuffer::decode(ProfileId::WaveXlrMk2, &[0; 34]).is_err());
}

#[test]
fn mk2_clipguard_requires_known_firmware_and_preserves_gain_lock() {
    let settings = [0xa5; 38];
    let base =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &settings, &[48, 3], &[100; 6]).unwrap();
    for version in [
        "",
        "Unavailable",
        "1.0.14",
        "2.0.0",
        "1.0",
        "1.0.15.extra",
        "-1.0.15",
    ] {
        let mut config = base.clone().with_firmware(version);
        let before = config.clone();
        assert_eq!(config.state().hardware_clipguard, None);
        assert!(
            config
                .apply(DeviceSetting::HardwareClipGuard(true))
                .is_err()
        );
        assert_eq!(config, before);
    }
    for flags in 0..=u8::MAX {
        for enabled in [false, true] {
            let mut original = settings;
            original[2] = flags;
            let mut config =
                ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &original, &[48, 3], &[100; 6])
                    .unwrap()
                    .with_firmware("1.0.15");
            config
                .apply(DeviceSetting::HardwareClipGuard(enabled))
                .unwrap();
            let mut expected = original;
            expected[2] = (flags & !0x06) | if enabled { 0 } else { 0x04 };
            assert_eq!(config.as_bytes(), expected);
            assert_eq!(config.state().hardware_clipguard, Some(enabled));
        }
    }
    let mut dock = ConfigBuffer::decode_dock(&settings, &[48, 3], &[100; 6])
        .unwrap()
        .with_firmware("1.0.15");
    assert_eq!(dock.state().hardware_clipguard, None);
    assert!(dock.apply(DeviceSetting::HardwareClipGuard(true)).is_err());
}

#[test]
fn mk2_device_gain_lock_is_firmware_scoped_and_preserves_every_other_bit() {
    let settings = [0xa5; 38];
    for version in ["", "Unavailable", "1.0.14", "2.0.0", "1.0.15.extra"] {
        let mut config =
            ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &settings, &[48, 3], &[100; 6])
                .unwrap()
                .with_firmware(version);
        let before = config.clone();
        assert_eq!(config.state().hardware_gain_lock, None);
        assert!(config.apply(DeviceSetting::HardwareGainLock(true)).is_err());
        assert_eq!(config, before);
    }
    for flags in 0..=u8::MAX {
        for enabled in [false, true] {
            let mut original = settings;
            original[2] = flags;
            let mut config =
                ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &original, &[48, 3], &[100; 6])
                    .unwrap()
                    .with_firmware("1.0.15");
            config
                .apply(DeviceSetting::HardwareGainLock(enabled))
                .unwrap();
            let mut expected = original;
            expected[2] = (flags & !8) | if enabled { 8 } else { 0 };
            assert_eq!(config.as_bytes(), expected);
            assert_eq!(config.state().hardware_gain_lock, Some(enabled));
            assert_eq!(config.state().hardware_clipguard, Some(flags & 0x06 == 0));
            assert_eq!(
                config
                    .blocks()
                    .map(|(selector, bytes)| (selector, bytes.to_vec()))
                    .collect::<Vec<_>>(),
                vec![(4, expected.to_vec()), (5, vec![48, 3]), (1, vec![100; 6])]
            );
        }
    }
    let mut dock = ConfigBuffer::decode_dock(&settings, &[48, 3], &[100; 6])
        .unwrap()
        .with_firmware("1.0.15");
    assert!(dock.apply(DeviceSetting::HardwareGainLock(true)).is_err());
}

#[test]
fn mk2_external_gain_requires_a_fresh_unlocked_settings_block() {
    let profile = ProfileId::WaveXlrMk2;
    let mut settings = [0x82; 38];
    settings[0] = 26;
    let decode = |settings: &[u8], firmware: &str| {
        ConfigBuffer::decode_vendor(profile, settings, &[16, 2], &[0; 6])
            .unwrap()
            .with_firmware(firmware)
    };
    let request = DeviceSetting::AdjustGainIfUnlocked(29);
    let mut unlocked = decode(&settings, "1.0.15");
    unlocked.apply(request).unwrap();
    let mut expected = settings;
    expected[0] = 55;
    assert_eq!(unlocked.as_bytes(), expected);

    let mut locked = settings;
    locked[2] |= 0x08;
    for (bytes, firmware) in [(&locked, "1.0.15"), (&settings, "1.0.14")] {
        let mut config = decode(bytes, firmware);
        assert_eq!(
            config.apply(request).unwrap_err().code,
            ErrorCode::DeviceGainLocked
        );
        assert_eq!(config.as_bytes(), bytes);
    }
    assert!(
        unlocked
            .apply(DeviceSetting::AdjustGainIfUnlocked(81))
            .is_err()
    );
    assert_eq!(
        validate_setting(ProfileId::WaveXlr, request)
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );
}

#[test]
fn mk2_voice_tune_strength_preserves_all_other_settings_and_clamps_writes() {
    let original = [0xa5; 38];
    let mut config =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &original, &[48, 3], &[100; 6]).unwrap();
    assert_eq!(config.state().voice_tune_strength, Some(165));
    for (input, expected) in [(0, 0), (50, 50), (100, 100), (u16::MAX, 100)] {
        config
            .apply(DeviceSetting::VoiceTuneStrength(input))
            .unwrap();
        let mut bytes = original;
        bytes[10] = expected;
        assert_eq!(config.as_bytes(), bytes);
        assert_eq!(
            config.state().voice_tune_strength,
            Some(u16::from(expected))
        );
        assert_eq!(config.state().hp_volume_db, -12.0);
        assert_eq!(config.state().monitor_mix, Some(100));
    }
    for profile in [ProfileId::WaveXlr, ProfileId::Wave3, ProfileId::XlrDockMk2] {
        assert!(
            openwave_core::protocol::validate_setting(
                profile,
                DeviceSetting::VoiceTuneStrength(50)
            )
            .is_err()
        );
    }
}

#[test]
fn dock_patches_preserve_reserved_bits_and_every_unrelated_block() {
    for flags in 0..=u8::MAX {
        let mut settings = [0xa5; 38];
        settings[0] = 35;
        settings[1] = flags;
        let headphones = [51, flags];
        let monitor = [100, 0x81, 0x32, 0x43, 0x54, 0x65];
        let original = ConfigBuffer::decode_dock(&settings, &headphones, &monitor).unwrap();
        assert_eq!(original.state().muted, flags & 1 != 0);
        assert_eq!(original.state().phantom, Some(flags & 2 != 0));
        assert_eq!(original.state().low_impedance, Some(flags & 2 != 0));
        assert_eq!(original.state().headphone_muted, Some(flags & 1 != 0));
        assert_eq!(original.state().monitor_linear, Some(false));
        assert_eq!(original.state().monitor_effects, Some(false));
        assert_eq!(original.state().hp_volume_db, -12.75);
        assert_eq!(original.state().gain_raw, 35);
        assert_eq!(original.state().monitor_mix, Some(100));
        assert_eq!(original.state().knob_mode, KnobMode::None);
        for setting in [
            DeviceSetting::GainRaw(80),
            DeviceSetting::Mute(false),
            DeviceSetting::Mute(true),
            DeviceSetting::Phantom(false),
            DeviceSetting::Phantom(true),
            DeviceSetting::HeadphoneDb(-60.0),
            DeviceSetting::LowImpedance(false),
            DeviceSetting::LowImpedance(true),
            DeviceSetting::HeadphoneMute(false),
            DeviceSetting::HeadphoneMute(true),
            DeviceSetting::MonitorMix(200),
            DeviceSetting::MonitorLinear(true),
            DeviceSetting::MonitorLinear(false),
            DeviceSetting::MonitorEffects(true),
            DeviceSetting::MonitorEffects(false),
        ] {
            let mut expected_settings = settings;
            let mut expected_headphones = headphones;
            let mut expected_monitor = monitor;
            match setting {
                DeviceSetting::GainRaw(_) => expected_settings[0] = 80,
                DeviceSetting::Mute(on) => expected_settings[1] = (flags & !1) | u8::from(on),
                DeviceSetting::Phantom(on) => {
                    expected_settings[1] = (flags & !2) | (u8::from(on) << 1)
                }
                DeviceSetting::HeadphoneDb(_) => expected_headphones[0] = 240,
                DeviceSetting::LowImpedance(on) => {
                    expected_headphones[1] = (flags & !2) | (u8::from(on) << 1)
                }
                DeviceSetting::HeadphoneMute(on) => {
                    expected_headphones[1] = (flags & !1) | u8::from(on)
                }
                DeviceSetting::MonitorMix(_) => expected_monitor[0] = 200,
                DeviceSetting::MonitorLinear(on) => expected_monitor[1] = u8::from(!on),
                DeviceSetting::MonitorEffects(on) => expected_monitor[2] = if on { 2 } else { 1 },
                DeviceSetting::LowCut(_)
                | DeviceSetting::Expander(_)
                | DeviceSetting::VoiceTune(_)
                | DeviceSetting::HardwareClipGuard(_)
                | DeviceSetting::HardwareGainLock(_)
                | DeviceSetting::AdjustGainIfUnlocked(_)
                | DeviceSetting::HardwareDsp(_, _)
                | DeviceSetting::HardwareEqEnabled(_)
                | DeviceSetting::HardwareEqBand(_, _)
                | DeviceSetting::HardwareLed(_)
                | DeviceSetting::CalibrationGain { .. }
                | DeviceSetting::CalibrationDynamics { .. }
                | DeviceSetting::CalibrationEq { .. }
                | DeviceSetting::VoiceTuneStrength(_)
                | DeviceSetting::Compressor(_) => {
                    unreachable!("Dock MK.2 does not expose these Wave XLR MK.2 controls")
                }
            }
            let mut patched = original.clone();
            patched.apply(setting).unwrap();
            assert_eq!(patched.as_bytes(), expected_settings);
            assert_eq!(
                patched.blocks().collect::<Vec<_>>(),
                vec![
                    (4, expected_settings.as_slice()),
                    (5, expected_headphones.as_slice()),
                    (1, expected_monitor.as_slice())
                ],
            );
        }
    }
}

#[test]
fn dock_bounds_rounding_and_nonfinite_rejection_preserve_observations() {
    let mut block = ConfigBuffer::decode_dock(&[255; 38], &[255; 2], &[255; 6]).unwrap();
    assert_eq!(block.state().gain_raw, 255);
    assert_eq!(block.state().hp_volume_db, -63.75);
    assert_eq!(block.state().monitor_mix, Some(255));
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let before = block.clone();
        assert_eq!(
            block
                .apply(DeviceSetting::HeadphoneDb(value))
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
        assert_eq!(block, before);
    }
    for (db, expected) in [
        (-100.0, -60.0),
        (-60.0, -60.0),
        (-59.875, -60.0),
        (-0.375, -0.5),
        (-0.125, 0.0),
        (-0.126, -0.25),
        (10.0, 0.0),
    ] {
        block.apply(DeviceSetting::HeadphoneDb(db)).unwrap();
        assert_eq!(block.state().hp_volume_db, expected);
    }
    for (value, expected) in [(0, 0), (80, 80), (81, 80), (u16::MAX, 80)] {
        block.apply(DeviceSetting::GainRaw(value)).unwrap();
        assert_eq!(block.state().gain_raw, expected);
    }
    for (value, expected) in [(0, 0), (100, 100), (200, 200), (201, 200), (u16::MAX, 200)] {
        block.apply(DeviceSetting::MonitorMix(value)).unwrap();
        assert_eq!(block.state().monitor_mix, Some(expected));
    }
}

#[test]
fn calibration_gain_requires_guarded_transaction_and_rejects_bad_admission() {
    use openwave_core::calibration::InputReference;
    let reference = InputReference {
        gain_raw: 30,
        muted: false,
        phantom: Some(true),
    };
    let setting = DeviceSetting::CalibrationGain {
        reference,
        gain_db: 42,
    };
    assert!(openwave_core::protocol::validate_setting(ProfileId::WaveXlrMk2, setting).is_ok());
    for profile in [ProfileId::Wave3, ProfileId::XlrDockMk2] {
        assert!(openwave_core::protocol::validate_setting(profile, setting).is_err());
    }
    let mut buffer =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6]).unwrap();
    let original = buffer.clone();
    assert!(buffer.apply(setting).is_err());
    assert_eq!(buffer.as_bytes(), original.as_bytes());
    for (reference, gain_db) in [
        (reference, 81),
        (
            InputReference {
                muted: true,
                ..reference
            },
            42,
        ),
        (
            InputReference {
                gain_raw: 81,
                ..reference
            },
            42,
        ),
    ] {
        assert!(
            openwave_core::protocol::validate_setting(
                ProfileId::WaveXlrMk2,
                DeviceSetting::CalibrationGain { reference, gain_db }
            )
            .is_err()
        );
    }
}

#[test]
fn calibration_dynamics_needs_guarded_path_and_exact_complete_values() {
    use openwave_core::calibration::{
        InputReference, Mk2DynamicsReference, Mk2DynamicsSettings, propose_mk2_dynamics,
    };
    use openwave_core::protocol::validate_setting;
    let proposal = propose_mk2_dynamics(&[-65.0; 180], &[-20.0; 300]).unwrap();
    let settings = Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap();
    let reference = Mk2DynamicsReference {
        input: InputReference {
            gain_raw: 30,
            muted: false,
            phantom: Some(true),
        },
        settings,
        expander: false,
        compressor: false,
    };
    let command = DeviceSetting::CalibrationDynamics {
        reference,
        settings,
    };
    assert!(validate_setting(ProfileId::WaveXlrMk2, command).is_ok());
    for profile in [ProfileId::Wave3, ProfileId::XlrDockMk2] {
        assert!(validate_setting(profile, command).is_err());
    }
    let mut buffer =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6]).unwrap();
    let original = buffer.clone();
    assert!(buffer.apply(command).is_err());
    assert_eq!(buffer, original);
    let mut incomplete = proposal.parameters;
    incomplete.remove(&openwave_core::hardware_dsp::DspParameter::ExpanderAttack);
    assert!(Mk2DynamicsSettings::from_dynamics(&incomplete).is_err());
    for bad in [f64::NAN, f64::INFINITY, 0.0, 3.1, 1.01] {
        let mut settings = settings;
        settings.0[1] = bad;
        assert!(
            validate_setting(
                ProfileId::WaveXlrMk2,
                DeviceSetting::CalibrationDynamics {
                    reference,
                    settings
                }
            )
            .is_err()
        );
    }
    let mut reference = reference;
    reference.input.muted = true;
    assert!(
        validate_setting(
            ProfileId::WaveXlrMk2,
            DeviceSetting::CalibrationDynamics {
                reference,
                settings
            }
        )
        .is_err()
    );
}

#[test]
fn calibration_eq_admission_requires_exact_values_and_a_verified_transaction() {
    use openwave_core::{
        calibration::{InputReference, Mk2EqReference},
        hardware_eq::{Band, Equalizer, Filter},
        protocol::validate_setting,
    };
    let band = Band {
        enabled: false,
        filter: Filter::Bell,
        gain_db: 0.0,
        frequency_hz: 1000.0,
        q: 1.0,
    };
    let equalizer = Equalizer {
        enabled: true,
        bands: [band; 4],
    };
    let reference = Mk2EqReference {
        input: InputReference {
            gain_raw: 30,
            muted: false,
            phantom: Some(true),
        },
        equalizer,
        low_cut: true,
    };
    let command = DeviceSetting::CalibrationEq {
        reference,
        equalizer,
        low_cut: false,
    };
    assert!(validate_setting(ProfileId::WaveXlrMk2, command).is_ok());
    for profile in [ProfileId::Wave3, ProfileId::XlrDockMk2] {
        assert!(validate_setting(profile, command).is_err());
    }
    let mut buffer =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0; 2], &[0; 6]).unwrap();
    let before = buffer.clone();
    assert!(buffer.apply(command).is_err());
    assert_eq!(buffer, before);
    for failure in 0..4 {
        let mut reference = reference;
        let mut equalizer = equalizer;
        match failure {
            0 => equalizer.bands[0].gain_db = f64::NAN,
            1 => equalizer.bands[0].gain_db = 0.13,
            2 => reference.input.muted = true,
            _ => reference.equalizer.bands[0].q = 100.0,
        }
        assert!(
            validate_setting(
                ProfileId::WaveXlrMk2,
                DeviceSetting::CalibrationEq {
                    reference,
                    equalizer,
                    low_cut: false
                }
            )
            .is_err()
        );
    }
}

#[test]
fn mk2_monitoring_options_follow_the_observed_routing_block() {
    // Routing block read from a Wave XLR MK.2 on firmware 1.0.15.
    let monitor = [0x00, 0x01, 0x02, 0x03, 0x02, 0x00];
    let config =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0; 38], &[0x13, 0x00], &monitor)
            .unwrap();
    assert_eq!(config.state().monitor_linear, Some(false));
    assert_eq!(config.state().monitor_effects, Some(true));
    for profile in [ProfileId::WaveXlr, ProfileId::Wave3] {
        assert!(
            openwave_core::protocol::validate_setting(profile, DeviceSetting::MonitorLinear(true))
                .is_err()
        );
        assert!(
            openwave_core::protocol::validate_setting(profile, DeviceSetting::MonitorEffects(true))
                .is_err()
        );
    }
}
