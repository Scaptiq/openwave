use openwave_core::hardware_eq::{self, Band, Filter};
use openwave_core::{model::DeviceSetting, profiles::ProfileId, protocol::ConfigBuffer};

#[test]
fn device_commands_require_known_firmware_and_layout_and_preserve_other_blocks() {
    let original = settings();
    let band = Band {
        gain_db: -3.0,
        ..hardware_eq::decode(&original).unwrap().bands[2]
    };
    for (profile, firmware, bytes, admitted) in [
        (ProfileId::WaveXlrMk2, "1.0.15", original, true),
        (ProfileId::WaveXlrMk2, "1.0.14", original, false),
        (ProfileId::WaveXlrMk2, "Unavailable", original, false),
        (ProfileId::WaveXlrMk2, "2.0.0", original, false),
        (ProfileId::WaveXlrMk2, "1.0.15", [0; 38], false),
        (ProfileId::XlrDockMk2, "1.0.15", original, false),
    ] {
        let config = ConfigBuffer::decode_vendor(profile, &bytes, &[48, 3], &[100; 6])
            .unwrap()
            .with_firmware(firmware);
        assert_eq!(config.state().hardware_eq.is_some(), admitted);
        for setting in [
            DeviceSetting::HardwareEqEnabled(false),
            DeviceSetting::HardwareEqBand(2, band),
        ] {
            let mut changed = config.clone();
            assert_eq!(changed.apply(setting).is_ok(), admitted);
            if !admitted {
                assert_eq!(changed, config);
                continue;
            }
            let mut expected = original;
            match setting {
                DeviceSetting::HardwareEqEnabled(_) => expected[2] &= !1,
                _ => expected[29] = 0xf4,
            }
            let blocks: Vec<_> = changed.blocks().collect();
            assert_eq!(
                blocks,
                vec![
                    (4, expected.as_slice()),
                    (5, [48, 3].as_slice()),
                    (1, [100; 6].as_slice())
                ]
            );
        }
        let mut unchanged = config.clone();
        assert!(
            unchanged
                .apply(DeviceSetting::HardwareEqBand(4, band))
                .is_err()
        );
        assert_eq!(unchanged, config);
    }
}

#[test]
fn scene_eq_round_trip_preserves_absence_and_refuses_malformed_bands() {
    use openwave_core::scenes::HardwarePatch;
    use serde_json::json;
    let absent = HardwarePatch::from_value(json!({})).unwrap();
    assert!(absent.hardware_eq.is_none());
    let eq = hardware_eq::decode(&settings()).unwrap();
    let patch = HardwarePatch::from_value(json!({"hardware_eq": eq})).unwrap();
    assert_eq!(patch.hardware_eq, Some(eq));
    assert_eq!(
        serde_json::from_value::<HardwarePatch>(serde_json::to_value(&patch).unwrap()).unwrap(),
        patch
    );
    let mut invalid = patch;
    invalid.hardware_eq.as_mut().unwrap().bands[0].q = f64::NAN;
    assert!(invalid.validate().is_err());
    for value in [
        json!(null),
        json!({"enabled":true,"bands":[]}),
        json!({"enabled":true,"bands":[{}, {}, {}, {}]}),
    ] {
        assert!(HardwarePatch::from_value(json!({"hardware_eq":value})).is_err());
    }
}

fn settings() -> [u8; 38] {
    let mut bytes = [0xa5; 38];
    // Documented MK.2 observations, including an unknown flag in band four.
    bytes[18..].copy_from_slice(&[
        0x01, 0x00, 60, 0, 0xf6, 0x03, 0x0d, 227, 0, 0x00, 0x05, 0x30, 0xbf, 0x02, 0xf2, 0x25,
        0x07, 0xfd, 0x27, 0xe8,
    ]);
    bytes
}

#[test]
fn documented_observations_round_trip_without_touching_unknown_bits() {
    let original = settings();
    let eq = hardware_eq::decode(&original).unwrap();
    assert!(eq.enabled);
    assert_eq!(eq.bands[2].filter, Filter::Bell);
    assert_eq!(eq.bands[2].gain_db, 12.0);
    assert_eq!(eq.bands[2].frequency_hz, 703.0);
    assert!((eq.bands[2].q - 0.60429639).abs() < 1e-8);
    let mut bytes = original;
    for (index, band) in eq.bands.into_iter().enumerate() {
        band.write(&mut bytes, index).unwrap();
    }
    assert_eq!(bytes, original);
    hardware_eq::set_enabled(&mut bytes, false);
    let mut expected = original;
    expected[2] = 0xa4;
    assert_eq!(bytes, expected);
    hardware_eq::set_enabled(&mut bytes, true);
    assert_eq!(bytes, original);
}

#[test]
fn all_filters_and_band_offsets_preserve_other_fields() {
    for (filter, wire) in [
        (Filter::HighPass, 0),
        (Filter::LowShelf, 2),
        (Filter::Bell, 4),
        (Filter::Notch, 6),
        (Filter::HighShelf, 8),
        (Filter::LowPass, 10),
    ] {
        for index in 0..4 {
            let mut original = settings();
            let offset = 18 + index * 5;
            original[offset] |= 0xf0;
            for enabled in [false, true] {
                let mut bytes = original;
                Band {
                    enabled,
                    filter,
                    gain_db: -0.25,
                    frequency_hz: 20000.0,
                    q: 0.1,
                }
                .write(&mut bytes, index)
                .unwrap();
                let mut expected = original;
                expected[offset..offset + 5].copy_from_slice(&[
                    0xf0 | wire | u8::from(enabled),
                    0xff,
                    0x20,
                    0x4e,
                    0xc0,
                ]);
                assert_eq!(bytes, expected);
                assert_eq!(
                    hardware_eq::decode(&bytes).unwrap().bands[index].filter,
                    filter
                );
            }
        }
    }
}

#[test]
fn quantization_clamping_and_rejection_are_explicit() {
    let base = hardware_eq::decode(&settings()).unwrap().bands[0];
    for (gain_db, frequency_hz, q, expected) in [
        (-100.0, 0.0, 0.0, [0xb0, 20, 0, 0xc0]),
        (100.0, 100000.0, 100.0, [0x50, 0x20, 0x4e, 0x40]),
        (0.375, 703.5, 1.0, [2, 0xc0, 2, 0]),
    ] {
        let mut bytes = settings();
        Band {
            gain_db,
            frequency_hz,
            q,
            ..base
        }
        .write(&mut bytes, 0)
        .unwrap();
        assert_eq!(bytes[19..23], expected);
    }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for band in [
            Band {
                gain_db: value,
                ..base
            },
            Band {
                frequency_hz: value,
                ..base
            },
            Band { q: value, ..base },
        ] {
            let mut bytes = settings();
            assert!(band.write(&mut bytes, 0).is_err());
            assert_eq!(bytes, settings());
        }
    }
    for index in [4, usize::MAX] {
        let mut bytes = settings();
        assert!(base.write(&mut bytes, index).is_err());
        assert_eq!(bytes, settings());
    }
    for (offset, value) in [(18, 12), (19, 81), (19, 175), (20, 0), (22, 65), (22, 191)] {
        let mut bytes = settings();
        bytes[offset] = value;
        assert!(hardware_eq::decode(&bytes).is_none());
    }
}

#[test]
fn every_valid_q_and_gain_wire_value_round_trips() {
    for q in -64i8..=64 {
        for gain in -80i8..=80 {
            let mut original = settings();
            original[19] = gain as u8;
            original[22] = q as u8;
            let band = hardware_eq::decode(&original).unwrap().bands[0];
            let mut bytes = original;
            band.write(&mut bytes, 0).unwrap();
            assert_eq!(bytes, original);
        }
    }
}

#[test]
fn exact_calibration_eq_rejects_silent_clamping_and_quantization() {
    use openwave_core::hardware_eq::{self, Band, Filter};
    let band = Band {
        enabled: true,
        filter: Filter::Bell,
        gain_db: 0.0,
        frequency_hz: 1000.0,
        q: 1.0,
    };
    let mut bytes = [0; 38];
    for index in 0..4 {
        band.write(&mut bytes, index).unwrap();
    }
    let eq = hardware_eq::decode(&bytes).unwrap();
    eq.validate_exact().unwrap();
    for field in 0..3 {
        for value in [f64::NAN, f64::INFINITY, -100.0, 100000.0, 0.13] {
            let mut changed = eq;
            match field {
                0 => changed.bands[0].gain_db = value,
                1 => changed.bands[0].frequency_hz = value,
                _ => changed.bands[0].q = value,
            }
            assert!(changed.validate_exact().is_err(), "field {field}: {value}");
        }
    }
}
