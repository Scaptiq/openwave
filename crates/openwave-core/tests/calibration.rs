use openwave_core::{
    calibration::{Metrics, analyze, analyze_tone, metrics_from_raw},
    effects::FxSettings,
};

fn pcm(left: i16, right: Option<i16>, frames: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity(frames * if right.is_some() { 4 } else { 2 });
    for _ in 0..frames {
        raw.extend(left.to_le_bytes());
        if let Some(right) = right {
            raw.extend(right.to_le_bytes());
        }
    }
    raw
}

fn tone(balance: f64, sub_db: f64, voice_low_db: f64, tilt_db: f64) -> Metrics {
    Metrics {
        peaks_db: Vec::new(),
        balance,
        sub_db,
        voice_low_db,
        tilt_db,
    }
}

#[test]
fn malformed_and_short_pcm_never_becomes_a_measurement() {
    for (raw, channels) in [
        (vec![], 2),
        (vec![0], 1),
        (vec![0, 0], 2),
        (pcm(20, None, 800), 1),
        (pcm(20, None, 24000), 3),
    ] {
        assert!(metrics_from_raw(&raw, channels).is_err());
    }
}

#[test]
fn all_complete_windows_preserve_opposite_polarity_stereo_and_louder_channel() {
    let metrics = metrics_from_raw(&pcm(8192, Some(-8192), 24000), 2).unwrap();
    assert_eq!(metrics.peaks_db.len(), 30);
    assert!((metrics.peaks_db[0] - -12.041199826559248).abs() < 1e-12);
    assert_eq!(metrics.balance, 1.0);
    let lopsided = metrics_from_raw(&pcm(8192, Some(0), 24000), 2).unwrap();
    assert_eq!(lopsided.balance, 0.0);
    assert_eq!(lopsided.peaks_db, metrics.peaks_db);
    let swapped = metrics_from_raw(&pcm(0, Some(8192), 24000), 2).unwrap();
    assert_eq!(swapped, lopsided);
    let partial = metrics_from_raw(&pcm(8192, None, 24799), 1).unwrap();
    assert_eq!(partial.peaks_db.len(), 30);
    assert_eq!(partial.balance, 1.0);
}

#[test]
fn silence_uses_minus_140_floor_without_nan_tone() {
    let metrics = metrics_from_raw(&pcm(0, Some(0), 24000), 2).unwrap();
    assert_eq!(metrics.peaks_db, vec![-140.0; 30]);
    assert_eq!(metrics.balance, 1.0);
    assert_eq!(metrics.sub_db, 0.0);
    assert_eq!(metrics.voice_low_db, 0.0);
    assert_eq!(metrics.tilt_db, 0.0);
}

#[test]
fn clipping_cannot_hide_in_one_channel_or_overflow_negative_full_scale() {
    for sample in [32767, -32768] {
        let error = metrics_from_raw(&pcm(sample, Some(0), 24000), 2).unwrap_err();
        assert!(error.message.contains("clipping"));
    }
    let mut raw = pcm(100, Some(0), 24000);
    for frame in 0..47 {
        raw[frame * 4..frame * 4 + 2].copy_from_slice(&32760_i16.to_le_bytes());
    }
    assert!(metrics_from_raw(&raw, 2).is_ok());
    raw[47 * 4..47 * 4 + 2].copy_from_slice(&32760_i16.to_le_bytes());
    assert!(
        metrics_from_raw(&raw, 2)
            .unwrap_err()
            .message
            .contains("clipping")
    );
}

#[test]
fn silence_quiet_speech_noise_and_clipping_are_not_safe_proposals() {
    for (floor, speech, reason) in [
        (-140.0, -140.0, "Speech"),
        (-90.0, -60.0, "quiet"),
        (-20.0, -5.0, "noise floor"),
        (-40.0, -25.0, "noise floor"),
        (-70.0, -0.01, "clipping"),
    ] {
        assert!(
            analyze(&vec![floor; 180], &vec![speech; 300])
                .unwrap_err()
                .message
                .contains(reason)
        );
    }
    for values in [
        vec![],
        vec![-30.0; 2],
        vec![f64::NAN; 30],
        vec![f64::INFINITY; 30],
        vec![1.0; 30],
        vec![-141.0; 30],
    ] {
        assert!(analyze(&[-70.0; 180], &values).is_err());
    }
}

#[test]
fn known_percentile_proposal_does_not_interpolate_or_modify_inputs() {
    let floor = vec![-65.0; 180];
    let mut speech = vec![-24.0; 270];
    speech.extend([-12.0; 30]);
    let original = speech.clone();
    let analysis = analyze(&floor, &speech).unwrap();
    assert_eq!(speech, original);
    assert_eq!(analysis.measured.floor_db, -65.0);
    assert_eq!(analysis.measured.quiet_voice_db, -24.0);
    assert_eq!(analysis.measured.loud_voice_db, -12.0);
    assert_eq!(analysis.fx.gate_thresh, -57.0);
    assert_eq!(analysis.fx.comp_thresh, -18.0);
    assert_eq!(analysis.fx.comp_ratio, 3.0);
    let low = analyze(&[-90.0; 180], &[-44.0; 300]).unwrap();
    assert_eq!(low.fx.gate_thresh, -70.0);
    assert_eq!(low.fx.comp_thresh, -30.0);
}

#[test]
fn decimal_and_integer_proposals_use_ties_to_even() {
    for (floor, rounded) in [(-56.25, -56.2), (-56.75, -56.8), (-56.95, -57.0)] {
        assert_eq!(
            analyze(&[floor; 180], &[-20.0; 300])
                .unwrap()
                .measured
                .floor_db,
            rounded
        );
    }
    let floor = tone(1.0, -10.0, -30.0, -15.0);
    for (tilt, shelf) in [(-16.0, 0.0), (-18.0, 2.0), (-14.0, 0.0), (-12.0, -2.0)] {
        assert_eq!(
            analyze_tone(&floor, &tone(1.0, -20.0, -20.0, tilt))
                .unwrap()
                .eq_high,
            shelf
        );
    }
}

#[test]
fn tone_protects_deep_voice_bounds_shelf_and_only_proposes_mono_when_needed() {
    let floor = tone(1.0, -2.0, -30.0, -15.0);
    let speech = tone(0.0, -20.0, -8.0, -40.0);
    let proposal = analyze_tone(&floor, &speech).unwrap();
    assert_eq!(proposal.lowcut, 80);
    assert_eq!(proposal.eq_high, 4.0);
    assert_eq!(proposal.mono, Some(true));
    let other = analyze_tone(&floor, &tone(1.0, -20.0, -20.0, -5.0)).unwrap();
    assert_eq!(other.lowcut, 120);
    assert_eq!(other.eq_high, -4.0);
    assert_eq!(other.mono, None);
    assert!(analyze_tone(&floor, &tone(1.0, -20.0, -20.0, f64::NAN)).is_err());
    assert!(analyze_tone(&floor, &tone(1.1, -20.0, -20.0, -10.0)).is_err());
}

#[test]
fn accepting_candidate_preserves_controls_not_proposed() {
    let existing = FxSettings {
        eq_low: 3.0,
        eq_mid: -2.0,
        mono: true,
        delay_ms: 25.0,
        ..FxSettings::default()
    };
    let original = existing.clone();
    let analysis = analyze(&[-65.0; 180], &[-20.0; 300]).unwrap();
    let tone = analyze_tone(
        &tone(1.0, -10.0, -30.0, -15.0),
        &tone(1.0, -20.0, -20.0, -20.0),
    )
    .unwrap();
    let candidate = analysis.proposed_settings(&existing, Some(&tone)).unwrap();
    assert_eq!(existing, original);
    assert_eq!(candidate.eq_low, 3.0);
    assert_eq!(candidate.eq_mid, -2.0);
    assert_eq!(candidate.delay_ms, 25.0);
    assert!(candidate.mono);
    assert!(candidate.gate && candidate.comp);
    assert_eq!(candidate.eq_high, 2.0);
}

#[test]
fn mk2_gain_candidate_targets_speech_without_sacrificing_transient_headroom() {
    use openwave_core::calibration::propose_mk2_gain;
    let floor = vec![-60.0; 60];
    let ordinary = propose_mk2_gain(&floor, &vec![-30.0; 60], 30).unwrap();
    assert_eq!(ordinary.proposed_db, 48);
    assert_eq!(ordinary.predicted_loud_voice_dbfs, -12.0);
    assert!(!ordinary.hardware_limited);
    let mut speech = vec![-30.0; 60];
    speech[0] = -8.2;
    let transient = propose_mk2_gain(&floor, &speech, 30).unwrap();
    assert_eq!(transient.proposed_db, 32);
    assert!(transient.predicted_peak_dbfs <= -6.0);
    assert_eq!(speech[0], -8.2, "proposal must not alter measurements");
    for gain in 0..=80 {
        let proposal = propose_mk2_gain(&floor, &speech, gain).unwrap();
        assert!(proposal.proposed_db <= 80);
        assert!(proposal.predicted_peak_dbfs <= -6.0);
    }
}

#[test]
fn mk2_gain_candidate_reports_limits_and_refuses_unrecoverable_measurements() {
    use openwave_core::calibration::propose_mk2_gain;
    let floor = vec![-60.0; 60];
    let upper = propose_mk2_gain(&floor, &vec![-30.0; 60], 75).unwrap();
    assert_eq!(upper.proposed_db, 80);
    assert!(upper.hardware_limited);
    assert_eq!(upper.predicted_loud_voice_dbfs, -25.0);
    let loud = propose_mk2_gain(&floor, &vec![-3.0; 60], 30).unwrap();
    assert_eq!(loud.proposed_db, 21);
    assert!(propose_mk2_gain(&floor, &vec![-3.0; 60], 0).is_err());
    assert!(propose_mk2_gain(&floor, &vec![-30.0; 60], 81).is_err());
    for invalid in [
        vec![0.0; 60],
        vec![f64::NAN; 60],
        vec![-30.0; 2],
        vec![-140.0; 60],
    ] {
        assert!(propose_mk2_gain(&floor, &invalid, 30).is_err());
    }
    assert!(propose_mk2_gain(&vec![-20.0; 60], &vec![-3.0; 60], 30).is_err());
}

#[test]
fn mk2_auto_gain_can_raise_clear_quiet_speech_but_cannot_improve_poor_snr() {
    use openwave_core::calibration::propose_mk2_gain;
    let floor = vec![-85.0; 60];
    let speech = vec![-55.0; 60];
    assert!(
        analyze(&floor, &speech).is_err(),
        "host effects still need usable input gain"
    );
    let gain = propose_mk2_gain(&floor, &speech, 10).unwrap();
    assert_eq!(gain.proposed_db, 53);
    assert_eq!(gain.predicted_loud_voice_dbfs, -12.0);
    assert!(!gain.hardware_limited);
    assert!(
        propose_mk2_gain(&vec![-65.0; 60], &speech, 10).is_err(),
        "gain cannot repair insufficient signal-to-noise ratio"
    );
    let upper = propose_mk2_gain(&floor, &speech, 60).unwrap();
    assert_eq!(upper.proposed_db, 80);
    assert!(upper.hardware_limited);
    assert_eq!(upper.predicted_loud_voice_dbfs, -35.0);
}

#[test]
fn mk2_dynamics_proposal_respects_speech_reserve_and_wire_roundtrip() {
    use openwave_core::{
        calibration::propose_mk2_dynamics,
        hardware_dsp::{self, DspParameter::*},
    };
    for floor in [-100.0, -75.0, -60.3, -45.0, -30.0] {
        for quiet in [-54.0, -40.3, -25.0, -10.0] {
            if quiet - floor < 18.0 {
                continue;
            }
            let mut speech = vec![quiet; 300];
            speech[150..].fill(-8.3_f64.max(quiet));
            let proposal = propose_mk2_dynamics(&[floor; 180], &speech).unwrap();
            assert!(proposal.parameters[&ExpanderThreshold] <= quiet - 6.0);
            assert_eq!(proposal.parameters[&CompressorMakeup], 0.0);
            let mut bytes = [0xa5; 38];
            let original = bytes;
            for (&parameter, &value) in &proposal.parameters {
                parameter.write(&mut bytes, value).unwrap();
            }
            assert_eq!(hardware_dsp::decode(&bytes).unwrap(), proposal.parameters);
            // Flags, gain, voice tuning and EQ must not become implicit DSP edits.
            for index in [0, 1, 2, 10, 18, 19, 20, 37] {
                assert_eq!(bytes[index], original[index]);
            }
        }
    }
}

#[test]
fn mk2_dynamics_rejects_unrepresentable_quiet_speech_and_bad_measurements() {
    use openwave_core::calibration::propose_mk2_dynamics;
    let floor = [-90.0; 180];
    let mut speech = vec![-55.0; 300];
    speech[150..].fill(-20.0);
    assert!(
        analyze(&floor, &speech).is_ok(),
        "host gate has a wider range"
    );
    assert!(propose_mk2_dynamics(&floor, &speech).is_err());
    for invalid in [
        vec![0.0; 300],
        vec![f64::NAN; 300],
        vec![-30.0; 2],
        vec![-85.0; 300],
    ] {
        assert!(propose_mk2_dynamics(&floor, &invalid).is_err());
    }
    assert!(propose_mk2_dynamics(&[-20.0; 180], &[-1.0; 300]).is_err());
}

#[test]
fn mk2_eq_proposal_protects_deep_voice_and_roundtrips_exact_hardware_values() {
    use openwave_core::{
        calibration::propose_mk2_eq,
        hardware_eq::{self, Filter},
    };
    let mut floor = tone(1.0, -2.0, -30.0, -15.0);
    floor.peaks_db = vec![-65.0; 180];
    let mut speech = tone(1.0, -20.0, -8.0, -40.0);
    speech.peaks_db = vec![-20.0; 300];
    for deep in [false, true] {
        speech.voice_low_db = if deep { -8.0 } else { -20.0 };
        let proposed = propose_mk2_eq(&floor, &speech).unwrap();
        let eq = proposed.equalizer;
        assert!(eq.enabled);
        assert!(
            !proposed.low_cut,
            "do not stack the separate low-cut filter"
        );
        assert_eq!(eq.bands[0].filter, Filter::HighPass);
        assert_eq!(eq.bands[0].frequency_hz, if deep { 80.0 } else { 120.0 });
        assert!(!eq.bands[1].enabled && !eq.bands[2].enabled);
        assert_eq!(eq.bands[3].filter, Filter::HighShelf);
        assert_eq!(eq.bands[3].gain_db, 4.0);
        assert!(!proposed.shelf_boost_limited);
        let mut bytes = [0xa5; 38];
        let original = bytes;
        hardware_eq::set_enabled(&mut bytes, eq.enabled);
        for (index, band) in eq.bands.into_iter().enumerate() {
            band.write(&mut bytes, index).unwrap();
        }
        assert_eq!(hardware_eq::decode(&bytes), Some(eq));
        assert_eq!(&bytes[3..18], &original[3..18]);
        assert_eq!(&bytes[..2], &original[..2]);
        assert_eq!(bytes[2] & !1, original[2] & !1);
        for index in [18, 23, 28, 33] {
            assert_eq!(bytes[index] & 0xf0, original[index] & 0xf0);
        }
    }
}

#[test]
fn mk2_eq_limits_nominal_boost_and_rejects_bad_or_unready_measurements() {
    use openwave_core::calibration::propose_mk2_eq;
    let mut floor = tone(1.0, -15.0, -30.0, -15.0);
    floor.peaks_db = vec![-65.0; 180];
    let mut speech = tone(1.0, -20.0, -20.0, -40.0);
    speech.peaks_db = vec![-20.0; 300];
    speech.peaks_db[0] = -8.1;
    let proposed = propose_mk2_eq(&floor, &speech).unwrap();
    assert_eq!(proposed.equalizer.bands[3].gain_db, 2.0);
    assert!(proposed.shelf_boost_limited);
    speech.tilt_db = -5.0;
    assert_eq!(
        propose_mk2_eq(&floor, &speech).unwrap().equalizer.bands[3].gain_db,
        -4.0
    );
    speech.tilt_db = -15.0;
    assert!(!propose_mk2_eq(&floor, &speech).unwrap().equalizer.bands[3].enabled);
    for invalid in [f64::NAN, 1.0] {
        speech.tilt_db = invalid;
        assert!(propose_mk2_eq(&floor, &speech).is_err());
    }
    speech.tilt_db = -15.0;
    for peak in [-5.9, 0.0, f64::INFINITY] {
        speech.peaks_db[0] = peak;
        assert!(propose_mk2_eq(&floor, &speech).is_err());
    }
    speech.peaks_db.clear();
    assert!(propose_mk2_eq(&floor, &speech).is_err());
}
