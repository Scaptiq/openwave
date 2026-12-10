// Exercise the production owner without opening USB or the host audio graph.
mod process {
    pub use openwave_runtime::process::*;
}
mod device {
    include!("../src/device.rs");
    fn fixture_lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        match mutex.lock() {
            Ok(guard) => guard,
            Err(_) => panic!("Dock fixture mutex poisoned"),
        }
    }

    fn eq_fixture() -> (
        SyncedDevice,
        Arc<Mutex<DockMemory>>,
        openwave_core::calibration::Mk2EqReference,
    ) {
        use openwave_core::{
            calibration::Mk2EqReference,
            hardware_eq::{Band, Filter},
        };
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let mut bytes = [0xa5; 38];
        bytes[0] = 30;
        bytes[1] = 0x12; // phantom and low cut, unmuted
        let band = Band {
            enabled: false,
            filter: Filter::Bell,
            gain_db: 0.0,
            frequency_hz: 1000.0,
            q: 1.0,
        };
        for index in 0..4 {
            band.write(&mut bytes, index).unwrap();
        }
        fixture_lock(&memory).blocks.insert(4, bytes.to_vec());
        let reference =
            Mk2EqReference::from_state(&backend.vendor.read_config().unwrap().state()).unwrap();
        fixture_lock(&memory).reads.clear();
        (backend, memory, reference)
    }

    #[test]
    fn calibration_eq_backend_refuses_mixed_batches_and_commits_only_readback() {
        let (mut backend, memory, reference) = eq_fixture();
        let mut equalizer = reference.equalizer;
        equalizer.bands[0].gain_db = -3.0;
        equalizer.bands[0].enabled = true;
        let command = DeviceSetting::CalibrationEq {
            reference,
            equalizer,
            low_cut: false,
        };
        for batch in [
            vec![command, DeviceSetting::Mute(true)],
            vec![DeviceSetting::Mute(true), command],
            vec![command, command],
        ] {
            assert!(backend.apply(&batch).is_err());
            assert!(fixture_lock(&memory).reads.is_empty());
            assert!(fixture_lock(&memory).writes.is_empty());
        }
        fixture_lock(&memory).ignore_write = true;
        assert!(backend.apply(&[command]).is_err());
        assert!(backend.mirror.last.is_none());
        fixture_lock(&memory).ignore_write = false;
        let state = backend.apply(&[command]).unwrap();
        assert_eq!(state.hardware_eq, Some(equalizer));
        assert_eq!(state.low_cut, Some(false));
        assert_eq!(backend.mirror.last.as_ref(), Some(&state));
    }

    #[test]
    fn calibration_eq_preserves_other_settings_and_requires_readback() {
        use openwave_core::calibration::Mk2EqReference;
        for failure in 0..4 {
            let (mut backend, memory, reference) = eq_fixture();
            let mut eq = reference.equalizer;
            eq.bands[0].gain_db = -3.0;
            eq.bands[0].enabled = true;
            eq.enabled = false;
            {
                let mut m = fixture_lock(&memory);
                m.blocks.get_mut(&4).unwrap()[3] ^= 0x20;
                m.blocks.get_mut(&5).unwrap()[0] = 70;
                m.fail_write = (failure == 1).then_some(4);
                m.short_write = failure == 2;
                m.ignore_write = failure == 3;
            }
            let original = fixture_lock(&memory).blocks.clone();
            let result = backend.vendor.apply_calibration_eq(reference, eq, false);
            assert_eq!(result.is_ok(), failure == 0);
            {
                let m = fixture_lock(&memory);
                assert_eq!(m.writes, [4]);
                assert_eq!(&m.blocks[&4][3..18], &original[&4][3..18]);
                assert_eq!(m.blocks[&4][0], original[&4][0]);
                assert_eq!(m.blocks[&4][1] & !0x10, original[&4][1] & !0x10);
                assert_eq!(m.blocks[&4][2] & !1, original[&4][2] & !1);
                for index in [18, 23, 28, 33] {
                    assert_eq!(m.blocks[&4][index] & 0xf0, original[&4][index] & 0xf0);
                }
                assert_eq!(m.blocks[&5], original[&5]);
                assert_eq!(m.blocks[&1], original[&1]);
            }
            if let Ok(state) = result {
                assert_eq!(state.hardware_eq, Some(eq));
                assert_eq!(state.low_cut, Some(false));
                backend
                    .vendor
                    .apply_calibration_eq(Mk2EqReference::from_state(&state).unwrap(), eq, false)
                    .unwrap();
                assert_eq!(fixture_lock(&memory).writes, [4]);
            }
        }
    }

    #[test]
    fn calibration_eq_refuses_stale_unknown_or_invalid_settings_without_writes() {
        for failure in 0..10 {
            let (mut backend, memory, reference) = eq_fixture();
            let mut eq = reference.equalizer;
            {
                let mut m = fixture_lock(&memory);
                let bytes = m.blocks.get_mut(&4).unwrap();
                match failure {
                    0 => bytes[0] += 1,
                    1 => bytes[1] ^= 1,
                    2 => bytes[1] ^= 2,
                    3 => bytes[1] ^= 0x10,
                    4 => bytes[2] ^= 1,
                    5 => bytes[19] = 4,
                    6 => bytes[18] = 0x0e, // unknown filter type
                    7 => m.short = Some(4),
                    8 => eq.bands[0].gain_db = 0.13,
                    _ => backend.vendor.usb_info.as_mut().unwrap().firmware = "2.0.0".into(),
                }
            }
            assert!(
                backend
                    .vendor
                    .apply_calibration_eq(reference, eq, false)
                    .is_err()
            );
            let m = fixture_lock(&memory);
            assert!(m.writes.is_empty());
            if failure >= 8 {
                assert!(m.reads.is_empty());
            }
        }
        let (mut backend, memory, reference) = eq_fixture();
        backend.vendor.unit.profile = ProfileId::XlrDockMk2;
        assert!(
            backend
                .vendor
                .apply_calibration_eq(reference, reference.equalizer, false)
                .is_err()
        );
        assert!(fixture_lock(&memory).reads.is_empty());
        assert!(fixture_lock(&memory).writes.is_empty());
    }

    fn dynamics_fixture() -> (SyncedDevice, Arc<Mutex<DockMemory>>, Mk2DynamicsReference) {
        use openwave_core::hardware_dsp::DspParameter;
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let mut bytes = [0xa5; 38];
        bytes[0] = 30;
        bytes[1] = 2; // Unmuted, phantom on, dynamics disabled.
        for parameter in DspParameter::ALL {
            parameter.write(&mut bytes, parameter.bounds().0).unwrap();
        }
        fixture_lock(&memory).blocks.insert(4, bytes.to_vec());
        let reference =
            Mk2DynamicsReference::from_state(&backend.vendor.read_config().unwrap().state())
                .unwrap();
        fixture_lock(&memory).reads.clear();
        (backend, memory, reference)
    }

    #[test]
    fn calibration_dynamics_backend_refuses_mixed_batches_and_commits_only_verified_state() {
        let (mut backend, memory, reference) = dynamics_fixture();
        let proposal =
            openwave_core::calibration::propose_mk2_dynamics(&[-65.0; 180], &[-20.0; 300]).unwrap();
        let settings = Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap();
        let command = DeviceSetting::CalibrationDynamics {
            reference,
            settings,
        };
        for batch in [
            vec![command, DeviceSetting::Mute(true)],
            vec![DeviceSetting::Mute(true), command],
            vec![command, command],
        ] {
            assert!(backend.apply(&batch).is_err());
            assert!(fixture_lock(&memory).reads.is_empty());
            assert!(fixture_lock(&memory).writes.is_empty());
        }
        fixture_lock(&memory).ignore_write = true;
        assert!(backend.apply(&[command]).is_err());
        assert!(backend.mirror.last.is_none());
        fixture_lock(&memory).ignore_write = false;
        let state = backend.apply(&[command]).unwrap();
        assert_eq!(state.hardware_dynamics, Some(proposal.parameters));
        assert_eq!(backend.mirror.last.as_ref(), Some(&state));
    }

    #[test]
    fn calibration_dynamics_preserves_fresh_unrelated_controls_and_verifies_write() {
        let proposal =
            openwave_core::calibration::propose_mk2_dynamics(&[-65.0; 180], &[-20.0; 300]).unwrap();
        for failure in 0..4 {
            let (mut backend, memory, reference) = dynamics_fixture();
            {
                let mut m = fixture_lock(&memory);
                m.blocks.get_mut(&4).unwrap()[2] ^= 0x40;
                m.blocks.get_mut(&5).unwrap()[0] = 70;
                m.blocks.get_mut(&1).unwrap()[0] = 123;
                m.fail_write = (failure == 1).then_some(4);
                m.short_write = failure == 2;
                m.ignore_write = failure == 3;
            }
            let original = fixture_lock(&memory).blocks.clone();
            let result = backend.vendor.apply_calibration_dynamics(
                reference,
                Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap(),
            );
            assert_eq!(result.is_ok(), failure == 0);
            {
                let m = fixture_lock(&memory);
                assert_eq!(m.writes, [4], "no retry or rollback after uncertain writes");
                for (&block, bytes) in &original {
                    if block == 4 {
                        for index in [0, 2, 10, 18, 19, 20, 37] {
                            assert_eq!(m.blocks[&4][index], bytes[index]);
                        }
                        assert_eq!(m.blocks[&4][1] & !0xa0, bytes[1] & !0xa0);
                    } else {
                        assert_eq!(&m.blocks[&block], bytes);
                    }
                }
            }
            if let Ok(state) = result {
                assert_eq!(state.hardware_dynamics.as_ref(), Some(&proposal.parameters));
                assert_eq!(state.expander, Some(true));
                assert_eq!(state.compressor, Some(true));
                backend
                    .vendor
                    .apply_calibration_dynamics(
                        Mk2DynamicsReference::from_state(&state).unwrap(),
                        Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap(),
                    )
                    .unwrap();
                assert_eq!(
                    fixture_lock(&memory).writes,
                    [4],
                    "unchanged proposal must not write"
                );
            }
        }
    }

    #[test]
    fn calibration_dynamics_refuses_stale_input_dynamics_and_invalid_candidates() {
        let proposal =
            openwave_core::calibration::propose_mk2_dynamics(&[-65.0; 180], &[-20.0; 300]).unwrap();
        for failure in 0..12 {
            let (mut backend, memory, reference) = dynamics_fixture();
            let mut parameters = Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap();
            {
                let mut m = fixture_lock(&memory);
                let bytes = m.blocks.get_mut(&4).unwrap();
                match failure {
                    0 => bytes[0] += 1,
                    1 => bytes[1] ^= 1,
                    2 => bytes[1] ^= 2,
                    3 => bytes[1] ^= 0x20,
                    4 => bytes[1] ^= 0x80,
                    5 => bytes[3] = (-50_i8) as u8,
                    6 => {
                        parameters.0[0] = -61.0;
                    }
                    7 => {
                        parameters.0[1] = 1.01;
                    }
                    8 => {
                        parameters.0[7] = f64::NAN;
                    }
                    9 => {
                        parameters.0[9] = 21.0;
                    }
                    10 => {
                        m.short = Some(4);
                    }
                    _ => {
                        backend.vendor.usb_info.as_mut().unwrap().firmware = "2.0.0".into();
                    }
                }
            }
            assert!(
                backend
                    .vendor
                    .apply_calibration_dynamics(reference, parameters)
                    .is_err()
            );
            let m = fixture_lock(&memory);
            assert!(m.writes.is_empty());
            if (6..=9).contains(&failure) || failure == 11 {
                assert!(m.reads.is_empty());
            }
        }
        let (mut backend, memory, reference) = dynamics_fixture();
        backend.vendor.unit.profile = ProfileId::XlrDockMk2;
        assert!(
            backend
                .vendor
                .apply_calibration_dynamics(
                    reference,
                    Mk2DynamicsSettings::from_dynamics(&proposal.parameters).unwrap()
                )
                .is_err()
        );
        assert!(fixture_lock(&memory).reads.is_empty());
        assert!(fixture_lock(&memory).writes.is_empty());
    }

    #[test]
    fn calibration_gain_backend_refuses_mixed_batches_and_uses_verified_path() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[2] &= !8;
        let reference = InputReference::from_state(&backend.vendor.read_config().unwrap().state());
        let gain = DeviceSetting::CalibrationGain {
            reference,
            gain_db: 42,
        };
        fixture_lock(&memory).reads.clear();
        for batch in [
            vec![gain, DeviceSetting::Mute(true)],
            vec![DeviceSetting::Mute(true), gain],
            vec![gain, gain],
        ] {
            assert!(backend.apply(&batch).is_err());
            let m = fixture_lock(&memory);
            assert!(m.reads.is_empty());
            assert!(m.writes.is_empty());
        }
        fixture_lock(&memory).ignore_write = true;
        assert!(backend.apply(&[gain]).is_err());
        assert_eq!(fixture_lock(&memory).blocks[&4][0], 30);
        fixture_lock(&memory).ignore_write = false;
        assert_eq!(backend.apply(&[gain]).unwrap().gain_raw, 42);
        assert_eq!(backend.mirror.last.as_ref().unwrap().gain_raw, 42);
    }

    #[test]
    fn calibration_gain_preserves_other_settings_and_requires_verified_readback() {
        for failure in 0..4 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            fixture_lock(&memory).blocks.get_mut(&4).unwrap()[2] &= !8;
            let reference =
                InputReference::from_state(&backend.vendor.read_config().unwrap().state());
            let original = fixture_lock(&memory).blocks.clone();
            assert_eq!(
                backend
                    .vendor
                    .apply_calibration_gain(reference, 30)
                    .unwrap()
                    .gain_raw,
                30
            );
            assert!(fixture_lock(&memory).writes.is_empty());
            {
                let mut m = fixture_lock(&memory);
                m.fail_write = (failure == 1).then_some(4);
                m.short_write = failure == 2;
                m.ignore_write = failure == 3;
            }
            let result = backend.vendor.apply_calibration_gain(reference, 42);
            assert_eq!(result.is_ok(), failure == 0);
            let m = fixture_lock(&memory);
            assert_eq!(m.writes, [4], "uncertain writes must never be retried");
            for (block, bytes) in &original {
                if *block == 4 {
                    assert_eq!(&m.blocks[block][1..], &bytes[1..]);
                } else {
                    assert_eq!(&m.blocks[block], bytes);
                }
            }
            if failure == 0 {
                assert_eq!(m.blocks[&4][0], 42);
            }
        }
    }

    #[test]
    fn calibration_gain_refuses_stale_locked_and_unsupported_inputs_without_writes() {
        let reference = InputReference {
            gain_raw: 30,
            muted: false,
            phantom: Some(true),
        };
        for profile in [
            ProfileId::WaveXlrMk2,
            ProfileId::XlrDockMk2,
            ProfileId::Wave3,
        ] {
            for firmware in ["Unavailable", "1.0.14", "2.0.0"] {
                let (mut backend, memory) = fixture_for(profile);
                backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
                assert!(
                    backend
                        .vendor
                        .apply_calibration_gain(reference, 42)
                        .is_err()
                );
                let m = fixture_lock(&memory);
                assert!(m.reads.is_empty());
                assert!(m.writes.is_empty());
            }
        }
        for failure in 0..6 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            {
                let mut m = fixture_lock(&memory);
                m.blocks.get_mut(&4).unwrap()[2] &= !8;
                match failure {
                    0 => m.blocks.get_mut(&4).unwrap()[0] += 1,
                    1 => m.blocks.get_mut(&4).unwrap()[1] |= 1,
                    2 => m.blocks.get_mut(&4).unwrap()[1] ^= 2,
                    3 => m.blocks.get_mut(&4).unwrap()[2] |= 8,
                    4 => m.short = Some(4),
                    _ => {}
                }
            }
            assert!(
                backend
                    .vendor
                    .apply_calibration_gain(reference, if failure == 5 { 81 } else { 42 })
                    .is_err()
            );
            let m = fixture_lock(&memory);
            assert!(m.writes.is_empty());
            if failure == 5 {
                assert!(m.reads.is_empty());
            }
        }
    }

    #[test]
    fn raw_capture_checks_session_reference_before_any_tap_write() {
        for changed in 0..3 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 0xa2;
            let reference =
                InputReference::from_state(&backend.vendor.read_config().unwrap().state());
            assert_eq!(
                backend
                    .vendor
                    .with_raw_capture_reference(Some(reference), || Ok(42))
                    .unwrap(),
                42
            );
            {
                let mut m = fixture_lock(&memory);
                m.writes.clear();
                let settings = m.blocks.get_mut(&4).unwrap();
                match changed {
                    0 => settings[0] += 1,
                    1 => settings[1] ^= 1,
                    _ => settings[1] ^= 2,
                }
            }
            let error = backend
                .vendor
                .with_raw_capture_reference(Some(reference), || -> Result<()> {
                    panic!("changed input must not start another measurement")
                })
                .unwrap_err();
            assert!(error.to_string().contains("no longer matches"));
            let m = fixture_lock(&memory);
            assert!(m.writes.is_empty());
            assert_eq!(m.blocks[&1][4], 0xa2);
        }
    }

    #[test]
    fn raw_capture_rejects_changed_input_parameters_and_still_restores_tap() {
        for tap in [0, 1, 2] {
            for change in 0..4 {
                let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
                backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
                fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 0xa0 | tap;
                let result = backend.vendor.with_raw_capture(|| {
                    let mut m = fixture_lock(&memory);
                    let settings = m.blocks.get_mut(&4).unwrap();
                    match change {
                        0 => settings[0] += 1,
                        1 => settings[1] ^= 1,
                        2 => settings[1] ^= 2,
                        _ => m.short = Some(4),
                    }
                    Ok(42)
                });
                assert!(result.is_err());
                let m = fixture_lock(&memory);
                assert_eq!(m.blocks[&1][4], 0xa0 | tap);
                assert_eq!(m.writes, if tap == 0 { vec![] } else { vec![1, 1] });
            }
        }
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[1] |= 1;
        assert!(
            backend
                .vendor
                .with_raw_capture(|| -> Result<()> {
                    panic!("a muted microphone cannot calibrate")
                })
                .is_err()
        );
        assert!(fixture_lock(&memory).writes.is_empty());
    }

    #[test]
    fn raw_capture_restores_tap_and_preserves_changes_made_during_capture() {
        for tap in 0..=2 {
            for cancelled in [false, true] {
                let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
                backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
                fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 0xa0 | tap;
                let result = backend.vendor.with_raw_capture(|| {
                    let mut m = fixture_lock(&memory);
                    let block = m.blocks.get_mut(&1).unwrap();
                    assert_eq!(block[4] & 3, 0);
                    // Hardware monitor movement and unrelated flags must survive.
                    block[0] = 123;
                    block[4] |= 0x40;
                    if cancelled {
                        Err(OperationError::new(ErrorCode::Cancelled, "cancelled"))
                    } else {
                        Ok(42)
                    }
                });
                assert_eq!(result.is_err(), cancelled);
                let m = fixture_lock(&memory);
                assert_eq!(m.blocks[&1], [123, 11, 22, 33, 0xe0 | tap, 55]);
                assert_eq!(m.writes, if tap == 0 { vec![] } else { vec![1, 1] });
            }
        }
    }

    #[test]
    fn raw_capture_refuses_unknown_layouts_and_unverified_switches() {
        for profile in [
            ProfileId::WaveXlrMk2,
            ProfileId::XlrDockMk2,
            ProfileId::Wave3,
        ] {
            for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
                let (mut backend, memory) = fixture_for(profile);
                backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
                fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 3;
                assert!(
                    backend
                        .vendor
                        .with_raw_capture(|| -> Result<()> {
                            panic!("unsupported tap must not record")
                        })
                        .is_err()
                );
                let m = fixture_lock(&memory);
                assert!(m.writes.is_empty());
                if profile != ProfileId::WaveXlrMk2 || firmware != "1.0.15" {
                    assert!(m.reads.is_empty());
                }
            }
        }
        for failure in 0..4 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            {
                let mut m = fixture_lock(&memory);
                m.blocks.get_mut(&1).unwrap()[4] = 0xa2;
                m.short = (failure == 0).then_some(1);
                m.fail_write = (failure == 1).then_some(1);
                m.ignore_write = failure == 2;
                m.short_write = failure == 3;
            }
            assert!(
                backend
                    .vendor
                    .with_raw_capture(|| -> Result<()> { panic!("unverified tap must not record") })
                    .is_err()
            );
            let m = fixture_lock(&memory);
            assert_eq!(m.blocks[&1][4], 0xa2);
            assert_eq!(m.writes.len(), [0, 1, 1, 2][failure]);
        }
    }

    #[test]
    fn raw_capture_restores_on_panic_and_reports_restoration_failure() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 0xa1;
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            backend
                .vendor
                .with_raw_capture(|| -> Result<()> { panic!("capture panic") })
        }));
        assert!(panic.is_err());
        assert_eq!(fixture_lock(&memory).blocks[&1][4], 0xa1);

        for failure in 0..3 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            fixture_lock(&memory).blocks.get_mut(&1).unwrap()[4] = 0xa1;
            let result = backend.vendor.with_raw_capture(|| {
                let mut m = fixture_lock(&memory);
                match failure {
                    0 => m.short = Some(1),
                    1 => m.fail_write = Some(1),
                    _ => m.blocks.get_mut(&1).unwrap()[4] = 0xa3,
                }
                Ok(42)
            });
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("restoration failed")
            );
            let m = fixture_lock(&memory);
            assert_eq!(m.blocks[&1][4], if failure == 2 { 0xa3 } else { 0xa0 });
            assert_eq!(m.writes.len(), if failure == 1 { 2 } else { 1 });
        }
    }

    #[test]
    fn status_block_passes_the_real_vendor_boundary_only_for_supported_mk2() {
        for profile in [ProfileId::WaveXlrMk2, ProfileId::XlrDockMk2] {
            for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
                let (mut backend, memory) = fixture_for(profile);
                backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
                fixture_lock(&memory).blocks.insert(6, vec![0xa5; 17]);
                let mut bytes = [0; 512];
                let result = backend.vendor.read_raw(6, &mut bytes);
                let allowed = profile == ProfileId::WaveXlrMk2 && firmware == "1.0.15";
                assert_eq!(result.is_ok(), allowed);
                let memory = fixture_lock(&memory);
                if allowed {
                    assert_eq!(result.unwrap(), 17);
                    assert_eq!(&bytes[..17], &[0xa5; 17]);
                    assert!(bytes[17..].iter().all(|byte| *byte == 0));
                    assert_eq!(memory.reads, [6]);
                } else {
                    assert!(memory.reads.is_empty());
                }
                assert!(memory.writes.is_empty());
            }
        }
    }

    #[test]
    fn meter_block_passes_the_real_vendor_boundary_only_for_supported_mk2() {
        for profile in [ProfileId::WaveXlrMk2, ProfileId::XlrDockMk2] {
            for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
                let (mut backend, memory) = fixture_for(profile);
                backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
                fixture_lock(&memory).blocks.insert(2, vec![0xa5; 21]);
                let mut bytes = [0; 512];
                let result = backend.vendor.read_raw(2, &mut bytes);
                let allowed = profile == ProfileId::WaveXlrMk2 && firmware == "1.0.15";
                assert_eq!(result.is_ok(), allowed);
                let memory = fixture_lock(&memory);
                if allowed {
                    assert_eq!(result.unwrap(), 21);
                    assert_eq!(&bytes[..21], &[0xa5; 21]);
                    assert!(bytes[21..].iter().all(|byte| *byte == 0));
                    assert_eq!(memory.reads, [2]);
                } else {
                    assert!(memory.reads.is_empty());
                }
                assert!(memory.writes.is_empty());
            }
        }
    }

    #[test]
    fn led_access_requires_supported_identity_and_full_block() {
        use openwave_core::hardware_led::*;
        for profile in [
            ProfileId::WaveXlrMk2,
            ProfileId::XlrDockMk2,
            ProfileId::Wave3,
        ] {
            for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
                let (mut backend, memory) = fixture_for(profile);
                backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
                let allowed = profile == ProfileId::WaveXlrMk2 && firmware == "1.0.15";
                assert_eq!(backend.vendor.read_led().is_ok(), allowed);
                let change = Change::Brightness {
                    target: BrightnessTarget::Ring,
                    percent: 50,
                };
                assert_eq!(backend.vendor.apply_led(&[change]).is_ok(), allowed);
                let m = fixture_lock(&memory);
                if allowed {
                    assert_eq!(m.writes, [BLOCK]);
                } else {
                    assert!(m.reads.is_empty());
                    assert!(m.writes.is_empty());
                }
            }
        }
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let mut bytes = [0; 512];
        assert_eq!(backend.vendor.read_raw(BLOCK, &mut bytes).unwrap(), LENGTH);
        assert!(bytes[LENGTH..].iter().all(|b| *b == 0));
        fixture_lock(&memory).short = Some(BLOCK);
        assert!(backend.vendor.read_led().is_err());
        assert!(
            backend
                .vendor
                .apply_led(&[Change::Brightness {
                    target: BrightnessTarget::Meter,
                    percent: 30
                }])
                .is_err()
        );
        assert!(fixture_lock(&memory).writes.is_empty());
    }

    #[test]
    fn led_edits_preserve_unrelated_blocks_and_verify_acknowledgement_and_readback() {
        use openwave_core::hardware_led::*;
        let change = Change::Color {
            mode: Mode::Headphones,
            rgb: Rgb {
                red: 1,
                green: 2,
                blue: 3,
            },
        };
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let original = fixture_lock(&memory).blocks.clone();
        assert!(
            backend
                .vendor
                .apply_led(&[
                    change,
                    Change::Brightness {
                        target: BrightnessTarget::Ring,
                        percent: 0
                    }
                ])
                .is_err()
        );
        assert!(fixture_lock(&memory).reads.is_empty());
        assert!(fixture_lock(&memory).writes.is_empty());
        let observed = backend.vendor.apply_led(&[change]).unwrap();
        assert_eq!(
            observed.color(Mode::Headphones),
            Color {
                red: 1,
                green: 2,
                blue: 3,
                white: 0
            }
        );
        for (selector, bytes) in &original {
            let m = fixture_lock(&memory);
            if *selector == BLOCK {
                for i in 0..LENGTH {
                    if !(19..23).contains(&i) {
                        assert_eq!(m.blocks[selector][i], bytes[i]);
                    }
                }
            } else {
                assert_eq!(&m.blocks[selector], bytes);
            }
        }
        backend.vendor.apply_led(&[change]).unwrap();
        assert_eq!(
            fixture_lock(&memory).writes,
            [BLOCK],
            "same value must not write again"
        );
        for failure in 0..3 {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
            {
                let mut m = fixture_lock(&memory);
                m.fail_write = (failure == 0).then_some(BLOCK);
                m.short_write = failure == 1;
                m.ignore_write = failure == 2;
            }
            assert!(backend.vendor.apply_led(&[change]).is_err());
            assert_eq!(
                fixture_lock(&memory).writes,
                [BLOCK],
                "no blind retry or rollback"
            );
        }
    }

    #[test]
    fn led_backend_keeps_audio_separate_and_recovers_observations() {
        use openwave_core::hardware_led::*;
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let setting = DeviceSetting::HardwareLed(Change::Brightness {
            target: BrightnessTarget::Ring,
            percent: 50,
        });
        for batch in [
            [setting, DeviceSetting::GainRaw(31)],
            [DeviceSetting::GainRaw(31), setting],
        ] {
            assert!(backend.apply(&batch).is_err());
            assert!(fixture_lock(&memory).reads.is_empty());
            assert!(fixture_lock(&memory).writes.is_empty());
        }
        let state = backend.apply(&[setting]).unwrap();
        assert_eq!(state.gain_raw, 30);
        assert_eq!(
            state
                .hardware_led
                .unwrap()
                .known()
                .unwrap()
                .brightness_raw(BrightnessTarget::Ring),
            128
        );
        assert_eq!(fixture_lock(&memory).writes, [BLOCK]);
        fixture_lock(&memory).short = Some(BLOCK);
        let (state, errors) = backend.poll().unwrap();
        assert!(errors.is_empty());
        assert!(matches!(state.hardware_led, Some(Observation::Unknown(_))));
        assert!(state.hardware_status.unwrap().known().is_some());
        assert!(state.hardware_meters.unwrap().known().is_some());
        assert_eq!(state.gain_raw, 30);
        fixture_lock(&memory).short = None;
        assert!(
            backend
                .poll()
                .unwrap()
                .0
                .hardware_led
                .unwrap()
                .known()
                .is_some()
        );
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.14".into();
        fixture_lock(&memory).reads.clear();
        assert!(backend.poll().unwrap().0.hardware_led.is_none());
        assert!(!fixture_lock(&memory).reads.contains(&BLOCK));
        assert!(backend.apply(&[setting]).is_err());
        assert_eq!(fixture_lock(&memory).writes, [BLOCK]);
    }

    #[test]
    fn libusb_setup_uses_each_profiles_wire_protocol_and_selected_block_bank() {
        // Literal setup bytes are protocol expectations, independent of the
        // constants and branches under test. Exercise the setup builder used by
        // UsbTransport itself, which the block-memory fixtures bypass.
        for (profile, bank, selectors, incoming, outgoing) in [
            (
                ProfileId::WaveXlr,
                0x3303,
                &[0, 1, 0x000a][..],
                (0xa1, 0x85),
                (0x21, 0x05),
            ),
            (
                ProfileId::Wave3,
                0x3303,
                &[0, 1, 0x000a][..],
                (0xa1, 0x85),
                (0x21, 0x05),
            ),
            (
                ProfileId::WaveXlrMk2,
                0x0203,
                &[0, 1, 2, 4, 5, 6, 0x0016][..],
                (0xc1, 0x01),
                (0x41, 0x01),
            ),
            (
                ProfileId::XlrDockMk2,
                0x0103,
                &[1, 4, 5][..],
                (0xc1, 0x01),
                (0x41, 0x01),
            ),
            (
                ProfileId::XlrDockMk2,
                0x0203,
                &[1, 4, 5][..],
                (0xc1, 0x01),
                (0x41, 0x01),
            ),
        ] {
            for &selector in selectors {
                for (direction, expected) in [
                    (rusb::Direction::In, incoming),
                    (rusb::Direction::Out, outgoing),
                ] {
                    let setup = control_setup(profile, direction, selector, bank);
                    assert_eq!(
                        (setup.request_type, setup.request, setup.value, setup.index),
                        (expected.0, expected.1, selector, bank),
                        "{profile:?} {direction:?} block {selector:#06x} bank {bank:#06x}",
                    );
                }
            }
        }
    }

    #[test]
    fn bank_selection_requires_every_block_and_never_masks_transport_failure() {
        for preferred_failure in [None, Some(4), Some(5), Some(1)] {
            let mut calls = Vec::new();
            let bank = detect_dock_bank(|bank, selector, bytes| {
                calls.push((bank, selector));
                if bank == 0x0103 && preferred_failure == Some(selector) {
                    return Ok(bytes.len() - 1);
                }
                Ok(bytes.len())
            })
            .unwrap();
            assert_eq!(
                bank,
                if preferred_failure.is_some() {
                    0x0203
                } else {
                    0x0103
                }
            );
            assert_eq!(
                calls
                    .iter()
                    .filter(|(b, _)| *b == bank)
                    .map(|(_, s)| *s)
                    .collect::<Vec<_>>(),
                [4, 5, 1]
            );
        }
        assert_eq!(
            detect_dock_bank(|bank, _, bytes| {
                if bank == 0x0103 {
                    Err(rusb::Error::Pipe)
                } else {
                    Ok(bytes.len())
                }
            })
            .unwrap(),
            0x0203
        );
        assert!(detect_dock_bank(|_, _, _| Err(rusb::Error::Pipe)).is_err());
        assert!(detect_dock_bank(|_, _, bytes| Ok(bytes.len() - 1)).is_err());
        for error in [
            rusb::Error::Io,
            rusb::Error::Timeout,
            rusb::Error::NoDevice,
            rusb::Error::Access,
        ] {
            let mut calls = 0;
            assert!(
                detect_dock_bank(|bank, _, _| {
                    assert_eq!(bank, 0x0103);
                    calls += 1;
                    Err(error)
                })
                .is_err()
            );
            assert_eq!(calls, if error == rusb::Error::Io { 2 } else { 1 });
        }
    }

    #[test]
    fn transient_read_error_retries_only_the_same_bank_and_block() {
        let mut first = true;
        let mut calls = Vec::new();
        assert_eq!(
            detect_dock_bank(|bank, block, bytes| {
                calls.push((bank, block));
                if first {
                    first = false;
                    Err(rusb::Error::Io)
                } else {
                    Ok(bytes.len())
                }
            })
            .unwrap(),
            0x0103
        );
        assert_eq!(calls, [(0x0103, 4), (0x0103, 4), (0x0103, 5), (0x0103, 1)]);
    }

    struct DockMemory {
        blocks: HashMap<u16, Vec<u8>>,
        reads: Vec<u16>,
        writes: Vec<u16>,
        short: Option<u16>,
        fail_write: Option<u16>,
        ignore_write: bool,
        short_write: bool,
        after_write: Option<(u16, usize, u8)>,
    }
    struct DockTransport(Arc<Mutex<DockMemory>>);
    impl Transport for DockTransport {
        fn read(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
            let mut memory = fixture_lock(&self.0);
            memory.reads.push(selector);
            let block = &memory.blocks[&selector];
            let length = block.len().min(bytes.len()) - usize::from(memory.short == Some(selector));
            bytes[..length].copy_from_slice(&block[..length]);
            Ok(length)
        }
        fn write(&mut self, selector: u16, bytes: &[u8]) -> Result<usize> {
            let mut memory = fixture_lock(&self.0);
            memory.writes.push(selector);
            if memory.fail_write == Some(selector) {
                return Err(OperationError::unavailable("simulated write failure"));
            }
            if memory.ignore_write {
                return Ok(bytes.len());
            }
            memory
                .blocks
                .get_mut(&selector)
                .unwrap()
                .copy_from_slice(bytes);
            if let Some((block, offset, value)) = memory.after_write.take() {
                memory.blocks.get_mut(&block).unwrap()[offset] = value;
            }
            Ok(bytes.len() - usize::from(memory.short_write))
        }
        fn unresponsive(&self) -> bool {
            false
        }
    }
    fn fixture() -> (SyncedDevice, Arc<Mutex<DockMemory>>) {
        fixture_for(ProfileId::XlrDockMk2)
    }
    fn fixture_for(profile: ProfileId) -> (SyncedDevice, Arc<Mutex<DockMemory>>) {
        let mut settings = vec![0xa5; 38];
        settings[0] = 30;
        settings[1] = 0xba; // Phantom on, mute off, unrelated DSP flags preserved.
        let memory = Arc::new(Mutex::new(DockMemory {
            blocks: [
                (4, settings),
                (5, vec![48, 0xf5]),
                (1, vec![100, 11, 22, 33, 44, 55]),
                (6, vec![0; 17]),
                (2, vec![240; 21]),
                (0x16, vec![0xa5; 61]),
            ]
            .into(),
            reads: Vec::new(),
            writes: Vec::new(),
            short: None,
            fail_write: None,
            ignore_write: false,
            short_write: false,
            after_write: None,
        }));
        let vendor = VendorDevice {
            unit: UnitId {
                profile,
                bus: 3,
                address: 8,
                incarnation: 1,
            },
            transport: Box::new(DockTransport(memory.clone())),
            usb_info: Some(DeviceInfo {
                serial: "FIXTURE".into(),
                api: "Unavailable".into(),
                firmware: "Unavailable".into(),
            }),
        };
        (
            SyncedDevice {
                vendor,
                alsa: None,
                mirror: Mirror::default(),
            },
            memory,
        )
    }

    #[test]
    fn telemetry_failure_does_not_disable_controls_and_next_poll_recovers() {
        use openwave_core::model::Observation;
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        {
            let mut m = fixture_lock(&memory);
            let status = m.blocks.get_mut(&6).unwrap();
            status[0] = 3;
            status[10..14].copy_from_slice(&48000u32.to_le_bytes());
            status[14] = 1;
        }
        let (state, errors) = backend.poll().unwrap();
        assert!(errors.is_empty());
        let status = state.hardware_status.unwrap();
        let status = status.known().unwrap();
        assert!(
            status.microphone_connected && status.headphones_connected && status.storing_settings
        );
        assert_eq!(status.sample_rate_hz, 48000);
        fixture_lock(&memory).short = Some(6);
        let (state, _) = backend.poll().unwrap();
        assert!(matches!(
            state.hardware_status,
            Some(Observation::Unknown(_))
        ));
        assert_eq!(state.gain_raw, 30);
        backend.apply(&[DeviceSetting::GainRaw(31)]).unwrap();
        fixture_lock(&memory).short = None;
        let (state, _) = backend.poll().unwrap();
        assert_eq!(state.gain_raw, 31);
        assert!(state.hardware_status.unwrap().known().is_some());
        assert_eq!(fixture_lock(&memory).writes, [4], "telemetry never writes");
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.14".into();
        fixture_lock(&memory).reads.clear();
        assert!(backend.poll().unwrap().0.hardware_status.is_none());
        assert!(!fixture_lock(&memory).reads.contains(&6));
    }

    #[test]
    fn meter_errors_are_independent_and_recover_without_writes() {
        use openwave_core::model::Observation;
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        {
            let mut m = fixture_lock(&memory);
            let bytes = m.blocks.get_mut(&2).unwrap();
            bytes[0] = 48;
            bytes[1] = 49;
            bytes[8] = 96;
            bytes[11] = 3;
        }
        let (state, errors) = backend.poll().unwrap();
        assert!(errors.is_empty());
        let observation = state.hardware_meters.unwrap();
        let meters = observation.known().unwrap();
        assert_eq!(meters.input.left_dbfs, Some(-12.0));
        assert_eq!(meters.input.right_dbfs, Some(-12.25));
        assert_eq!(meters.expander.reduction_db, 24.0);
        assert_eq!(meters.compressor.reduction_db, 0.75);
        fixture_lock(&memory).short = Some(2);
        let (state, _) = backend.poll().unwrap();
        assert!(matches!(
            state.hardware_meters,
            Some(Observation::Unknown(_))
        ));
        assert!(state.hardware_status.unwrap().known().is_some());
        assert_eq!(state.gain_raw, 30);
        let applied = backend.apply(&[DeviceSetting::GainRaw(31)]).unwrap();
        assert!(
            applied.hardware_meters.is_none(),
            "config cannot fabricate a meter sample"
        );
        fixture_lock(&memory).short = Some(6);
        let (state, _) = backend.poll().unwrap();
        assert!(state.hardware_meters.unwrap().known().is_some());
        assert!(matches!(
            state.hardware_status,
            Some(Observation::Unknown(_))
        ));
        assert_eq!(state.gain_raw, 31);
        assert_eq!(fixture_lock(&memory).writes, [4]);
        for firmware in ["1.0.14", "Unavailable", "2.0.0"] {
            backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
            fixture_lock(&memory).reads.clear();
            assert!(backend.poll().unwrap().0.hardware_meters.is_none());
            assert!(!fixture_lock(&memory).reads.contains(&2));
        }
        let (mut dock, memory) = fixture_for(ProfileId::XlrDockMk2);
        dock.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        assert!(dock.poll().unwrap().0.hardware_meters.is_none());
        assert!(!fixture_lock(&memory).reads.contains(&2));
    }

    #[test]
    fn dock_poll_is_read_only_and_controls_preserve_other_blocks_and_phantom() {
        let (mut backend, memory) = fixture();
        let (state, issues) = backend.poll().unwrap();
        assert!(issues.is_empty());
        assert_eq!(
            (state.gain_raw, state.muted, state.hp_volume_db),
            (30, false, -12.0)
        );
        assert_eq!(state.phantom, Some(true));
        assert!(fixture_lock(&memory).writes.is_empty());
        let original = fixture_lock(&memory).blocks.clone();
        let state = backend
            .apply(&[DeviceSetting::GainRaw(31), DeviceSetting::Mute(true)])
            .unwrap();
        assert_eq!(
            (state.gain_raw, state.muted, state.phantom),
            (31, true, Some(true))
        );
        {
            let m = fixture_lock(&memory);
            assert_eq!(m.writes, [4]);
            assert_eq!(&m.blocks[&4][2..], &original[&4][2..]);
            assert_eq!(m.blocks[&4][1], 0xbb);
            assert_eq!(m.blocks[&5], original[&5]);
            assert_eq!(m.blocks[&1], original[&1]);
        }
        let state = backend
            .apply(&[
                DeviceSetting::HeadphoneDb(-12.375),
                DeviceSetting::LowImpedance(true),
            ])
            .unwrap();
        assert_eq!(state.hp_volume_db, -12.5);
        assert_eq!(state.low_impedance, Some(true));
        backend.apply(&[DeviceSetting::MonitorMix(150)]).unwrap();
        let m = fixture_lock(&memory);
        assert_eq!(m.writes, [4, 5, 1]);
        assert_eq!(m.blocks[&5], [50, 0xf7]);
        assert_eq!(m.blocks[&1], [150, 11, 22, 33, 44, 55]);
        assert_eq!(m.blocks[&4][1] & 2, 2);
    }

    #[test]
    fn wave_xlr_mk2_writes_each_changed_vendor_block() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend
            .apply(&[
                // The fixture starts with bit 0x10 set, so disable it to
                // exercise the MK.2 settings-block write.
                DeviceSetting::LowCut(false),
                DeviceSetting::HeadphoneDb(-20.0),
                DeviceSetting::MonitorMix(150),
            ])
            .unwrap();
        let memory = fixture_lock(&memory);
        assert_eq!(memory.writes, [4, 5, 1]);
        assert_eq!(memory.blocks[&4][1] & 0x10, 0);
        assert_eq!(memory.blocks[&5][0], 80);
        assert_eq!(memory.blocks[&1][0], 150);
    }

    #[test]
    fn mk2_guarded_gain_reads_the_lock_before_writing_and_verifies_only_the_gain() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let unlocked = fixture_lock(&memory).blocks[&4][2] & !0x08;
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[2] = unlocked;
        assert_eq!(backend.poll().unwrap().0.hardware_gain_lock, Some(false));

        let locked = unlocked | 0x08;
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[2] = locked;
        let command = DeviceSetting::AdjustGainIfUnlocked(1);
        assert_eq!(
            backend.apply(&[command]).unwrap_err().code,
            ErrorCode::DeviceGainLocked
        );
        {
            let mut observed = fixture_lock(&memory);
            assert!(observed.writes.is_empty());
            let settings = observed.blocks.get_mut(&4).unwrap();
            settings[0] = 60;
            settings[2] = unlocked;
            observed.after_write = Some((4, 2, locked));
        }
        let state = backend.apply(&[command]).unwrap();
        assert_eq!(state.gain_raw, 61);
        assert_eq!(state.hardware_gain_lock, Some(true));
        assert_eq!(fixture_lock(&memory).writes, [4]);

        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[2] = unlocked;
        assert_eq!(backend.apply(&[command]).unwrap().gain_raw, 62);
        assert_eq!(
            backend
                .apply(&[DeviceSetting::AdjustGainIfUnlocked(80)])
                .unwrap()
                .gain_raw,
            80
        );
        assert_eq!(backend.apply(&[command]).unwrap().gain_raw, 80);
        assert_eq!(fixture_lock(&memory).writes, [4, 4, 4]);
    }

    #[test]
    fn mk2_settings_report_an_acknowledged_but_ignored_write() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        fixture_lock(&memory).ignore_write = true;
        let error = backend.apply(&[DeviceSetting::GainRaw(31)]).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.to_string().contains("readback differs"));

        let memory = fixture_lock(&memory);
        assert_eq!(memory.blocks[&4][0], 30);
        assert_eq!(memory.reads, [4, 5, 1, 4, 5, 1]);
        assert_eq!(memory.writes, [4], "no retry or rollback");
    }

    #[test]
    fn mk2_settings_verify_final_batch_values_and_return_unrelated_physical_changes() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        // After the Low Cut write, the device's mute button sets an unrelated
        // flag in the same byte before readback.
        fixture_lock(&memory).after_write = Some((4, 1, 0xab));
        let state = backend
            .apply(&[
                DeviceSetting::LowCut(true),
                DeviceSetting::LowCut(false),
                DeviceSetting::HeadphoneDb(-12.375),
            ])
            .unwrap();
        assert_eq!(state.low_cut, Some(false));
        assert!(state.muted);
        assert_eq!(state.hp_volume_db, -12.5);

        let memory = fixture_lock(&memory);
        assert_eq!(memory.blocks[&4][1], 0xab);
        assert_eq!(memory.reads, [4, 5, 1, 4, 5, 1]);
        assert_eq!(memory.writes, [4, 5]);
    }

    #[test]
    fn mk2_device_gain_lock_requires_connection_firmware_and_writes_only_settings() {
        for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
            let before = fixture_lock(&memory).blocks.clone();
            let locked = before[&4][2] & 8 == 0;
            let result = backend.apply(&[DeviceSetting::HardwareGainLock(locked)]);
            let m = fixture_lock(&memory);
            if firmware == "1.0.15" {
                assert_eq!(result.unwrap().hardware_gain_lock, Some(locked));
                assert_eq!(m.writes, [4]);
                let mut expected = before;
                expected.get_mut(&4).unwrap()[2] ^= 8;
                assert_eq!(m.blocks, expected);
            } else {
                assert!(result.is_err());
                assert!(m.writes.is_empty());
                assert_eq!(m.blocks, before);
            }
        }
    }

    #[test]
    fn mk2_clipguard_uses_connection_firmware_and_never_writes_unknown_layouts() {
        for firmware in ["Unavailable", "1.0.14", "2.0.0", "1.0.15"] {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            backend.vendor.usb_info.as_mut().unwrap().firmware = firmware.into();
            let before = fixture_lock(&memory).blocks.clone();
            // Request the opposite of the fixture's limiter mode so a write occurs.
            let enable = before[&4][2] & 0x06 != 0;
            let result = backend.apply(&[DeviceSetting::HardwareClipGuard(enable)]);
            let m = fixture_lock(&memory);
            if firmware == "1.0.15" {
                assert_eq!(result.unwrap().hardware_clipguard, Some(enable));
                assert_eq!(m.writes, [4]);
                let mut expected = before;
                let mode = if enable { 0 } else { 0x04 };
                expected.get_mut(&4).unwrap()[2] = (expected[&4][2] & !0x06) | mode;
                assert_eq!(m.blocks, expected);
            } else {
                assert!(result.is_err());
                assert!(m.writes.is_empty());
                assert_eq!(m.blocks, before);
            }
        }
    }

    #[test]
    fn mk2_firmware_is_decoded_once_and_cached_for_that_connection() {
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info = None;
        let mut identity = vec![0; 117];
        identity[5..8].copy_from_slice(&[1, 0, 15]);
        fixture_lock(&memory).blocks.insert(0, identity);
        assert!(backend.poll().unwrap().0.hardware_clipguard.is_some());
        backend.poll().unwrap();
        let m = fixture_lock(&memory);
        assert_eq!(m.reads.iter().filter(|&&selector| selector == 0).count(), 1);
        assert!(m.writes.is_empty());
    }

    #[test]
    fn mk2_eq_uses_fresh_settings_and_one_write_for_a_scene_batch() {
        use openwave_core::hardware_eq::{Band, Filter};
        let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
        backend.vendor.usb_info.as_mut().unwrap().firmware = "1.0.15".into();
        let band = Band {
            enabled: true,
            filter: Filter::Bell,
            gain_db: 0.0,
            frequency_hz: 1000.0,
            q: 1.0,
        };
        let mut bytes = [0xa5; 38];
        for index in 0..4 {
            band.write(&mut bytes, index).unwrap();
        }
        fixture_lock(&memory).blocks.insert(4, bytes.to_vec());
        let polled = backend.poll().unwrap().0.hardware_eq.unwrap();
        assert_eq!(polled.bands, [band; 4]);
        let changed = Band {
            gain_db: -3.0,
            ..band
        };
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[0] = 45;
        let mut commands: Vec<_> = (0..4)
            .map(|index| DeviceSetting::HardwareEqBand(index, changed))
            .collect();
        commands.push(DeviceSetting::HardwareEqEnabled(false));
        let state = backend.apply(&commands).unwrap();
        assert_eq!(state.gain_raw, 45);
        assert_eq!(state.hardware_eq.unwrap().bands, [changed; 4]);
        let mut expected = bytes;
        expected[0] = 45;
        expected[2] &= !1;
        for offset in [19, 24, 29, 34] {
            expected[offset] = 0xf4;
        }
        {
            let m = fixture_lock(&memory);
            assert_eq!(m.writes, [4]);
            assert_eq!(m.blocks[&4], expected);
            assert_eq!(m.blocks[&5], [48, 0xf5]);
            assert_eq!(m.blocks[&1], [100, 11, 22, 33, 44, 55]);
        }
        backend.apply(&commands).unwrap();
        assert_eq!(fixture_lock(&memory).writes, [4]);
        // A newly observed invalid layout must prevent the next write.
        fixture_lock(&memory).blocks.get_mut(&4).unwrap()[18] = 0x0e;
        assert!(
            backend
                .apply(&[DeviceSetting::HardwareEqEnabled(true)])
                .is_err()
        );
        assert_eq!(fixture_lock(&memory).writes, [4]);
    }

    #[test]
    fn mk2_dsp_updates_preserve_other_controls_and_skip_unchanged_writes() {
        for (mask, setting) in [
            (0x10, DeviceSetting::LowCut as fn(bool) -> DeviceSetting),
            (0x20, DeviceSetting::Expander),
            (0x40, DeviceSetting::VoiceTune),
            (0x80, DeviceSetting::Compressor),
        ] {
            let (mut backend, memory) = fixture_for(ProfileId::WaveXlrMk2);
            let original = fixture_lock(&memory).blocks.clone();
            let enabled = original[&4][1] & mask != 0;
            backend.apply(&[setting(enabled)]).unwrap();
            assert!(fixture_lock(&memory).writes.is_empty());

            let state = backend.apply(&[setting(!enabled)]).unwrap();
            let observed = match mask {
                0x10 => state.low_cut,
                0x20 => state.expander,
                0x40 => state.voice_tune,
                _ => state.compressor,
            };
            assert_eq!(observed, Some(!enabled));
            let mut expected = original.clone();
            expected.get_mut(&4).unwrap()[1] ^= mask;
            {
                let m = fixture_lock(&memory);
                assert_eq!(m.writes, [4]);
                assert_eq!(m.blocks, expected);
            }
            // A physical gain adjustment between commands must survive restoration
            // of the DSP bit; the owner must read fresh settings for each edit.
            fixture_lock(&memory).blocks.get_mut(&4).unwrap()[0] = 45;
            backend.apply(&[setting(enabled)]).unwrap();
            let mut restored = original;
            restored.get_mut(&4).unwrap()[0] = 45;
            let m = fixture_lock(&memory);
            assert_eq!(m.writes, [4, 4]);
            assert_eq!(m.blocks, restored);
        }
    }

    #[test]
    fn incomplete_or_invalid_config_cannot_write_and_failed_write_is_not_replayed() {
        for selector in [4, 5, 1] {
            let (mut backend, memory) = fixture();
            fixture_lock(&memory).short = Some(selector);
            assert!(backend.apply(&[DeviceSetting::Mute(true)]).is_err());
            assert!(fixture_lock(&memory).writes.is_empty());
        }
        let (mut backend, memory) = fixture();
        assert!(
            backend
                .apply(&[
                    DeviceSetting::Mute(true),
                    DeviceSetting::HeadphoneDb(f64::NAN)
                ])
                .is_err()
        );
        assert!(fixture_lock(&memory).reads.is_empty());
        assert!(backend.vendor.read_raw(3, &mut [0; 38]).is_err());
        assert!(backend.vendor.read_meters().is_err());
        assert!(fixture_lock(&memory).reads.is_empty());
        fixture_lock(&memory).fail_write = Some(5);
        assert!(
            backend
                .apply(&[
                    DeviceSetting::HeadphoneDb(-20.0),
                    DeviceSetting::MonitorMix(200)
                ])
                .is_err()
        );
        let m = fixture_lock(&memory);
        assert_eq!(m.writes, [5]);
        assert_eq!(m.blocks[&5], [48, 0xf5]);
        assert_eq!(m.blocks[&1][0], 100);
    }
}
