use openwave_core::hardware_led::*;

#[test]
fn led_settings_require_mk2_and_cannot_patch_the_audio_block() {
    use openwave_core::{
        model::DeviceSetting,
        profiles::ProfileId,
        protocol::{ConfigBuffer, validate_setting},
    };
    let setting = DeviceSetting::HardwareLed(Change::Brightness {
        target: BrightnessTarget::Ring,
        percent: 40,
    });
    assert!(validate_setting(ProfileId::WaveXlrMk2, setting).is_ok());
    for profile in [ProfileId::XlrDockMk2, ProfileId::Wave3] {
        assert!(validate_setting(profile, setting).is_err());
    }
    let mut config =
        ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, &[0xa5; 38], &[0; 2], &[0; 6])
            .unwrap()
            .with_firmware("1.0.15");
    let before = config.clone();
    assert!(config.apply(setting).is_err());
    assert_eq!(config, before);
    assert!(config.state().hardware_led.is_none());
}

#[test]
fn exact_length_and_lossless_unusual_observations() {
    for length in 0..=122 {
        assert_eq!(LedBlock::decode(&vec![0; length]).is_ok(), length == LENGTH);
    }
    let bytes = std::array::from_fn::<_, LENGTH, _>(|i| i as u8);
    let mut block = LedBlock::decode(&bytes).unwrap();
    assert_eq!(block.brightness_raw(BrightnessTarget::Ring), 0);
    assert_eq!(block.brightness_raw(BrightnessTarget::Meter), 2);
    assert_eq!(
        block.color(Mode::Gain),
        Color {
            red: 13,
            green: 12,
            blue: 11,
            white: 14
        }
    );
    block.apply(&[]).unwrap();
    assert_eq!(block.as_bytes(), &bytes);
}

#[test]
fn every_brightness_edit_preserves_other_channels_and_reserved_bytes() {
    for (target, offset) in [(BrightnessTarget::Ring, 0), (BrightnessTarget::Meter, 2)] {
        for percent in 0..=255 {
            let original = std::array::from_fn::<_, LENGTH, _>(|i| i as u8 * 3);
            let mut block = LedBlock::decode(&original).unwrap();
            let result = block.apply(&[Change::Brightness { target, percent }]);
            assert_eq!(result.is_ok(), (3..=100).contains(&percent));
            for i in 0..LENGTH {
                if i != offset || result.is_err() {
                    assert_eq!(block.as_bytes()[i], original[i]);
                }
            }
            if result.is_ok() {
                let raw = block.brightness_raw(target);
                assert!(raw >= 8);
                assert_eq!((u16::from(raw) * 100 + 127) / 255, u16::from(percent));
            }
        }
    }
}

#[test]
fn color_edits_are_mode_scoped_and_invalid_batches_do_not_mutate() {
    for (mode, at) in [
        (Mode::Gain, 11),
        (Mode::Headphones, 19),
        (Mode::Monitor, 27),
        (Mode::Mute, 3),
    ] {
        for (rgb, expected) in [
            (
                Rgb {
                    red: 1,
                    green: 2,
                    blue: 3,
                },
                [3, 2, 1, 0],
            ),
            (
                Rgb {
                    red: 255,
                    green: 255,
                    blue: 255,
                },
                [0, 0, 0, 255],
            ),
        ] {
            let original = [0xa5; LENGTH];
            let mut block = LedBlock::decode(&original).unwrap();
            let color = Change::Color { mode, rgb };
            assert!(
                block
                    .apply(&[
                        color,
                        Change::Brightness {
                            target: BrightnessTarget::Ring,
                            percent: 0
                        }
                    ])
                    .is_err()
            );
            assert_eq!(block.as_bytes(), &original);
            block.apply(&[color]).unwrap();
            assert_eq!(&block.as_bytes()[at..at + 4], &expected);
            for i in 0..LENGTH {
                if !(at..at + 4).contains(&i) {
                    assert_eq!(block.as_bytes()[i], original[i]);
                }
            }
        }
    }
}

#[test]
fn dial_mode_follows_byte_60() {
    use openwave_core::protocol::KnobMode;
    let mut bytes = [0u8; LENGTH];
    for (raw, mode) in [
        (1, Some(KnobMode::Gain)),
        (3, Some(KnobMode::Headphones)),
        (4, Some(KnobMode::MonitorMix)),
        (0, None),
        (2, None),
        (5, None),
    ] {
        bytes[60] = raw;
        assert_eq!(LedBlock::decode(&bytes).unwrap().dial_mode(), mode);
    }
}
