use openwave_core::{
    hardware_dsp::DspParameter as P, model::DeviceSetting, profiles::ProfileId,
    protocol::ConfigBuffer,
};

fn settings() -> [u8; 38] {
    let mut bytes = [0xa5; 38];
    bytes[3..18].copy_from_slice(&[0xd4, 0x20, 10, 0, 200, 0, 24, 50, 0xf4, 4, 10, 0, 100, 0, 6]);
    bytes
}
fn config(bytes: &[u8; 38]) -> ConfigBuffer {
    ConfigBuffer::decode_vendor(ProfileId::WaveXlrMk2, bytes, &[48, 3], &[100; 6])
        .unwrap()
        .with_firmware("1.0.15")
}

#[test]
fn documented_defaults_and_independent_wire_examples_round_trip() {
    let bytes = settings();
    let values = config(&bytes).state().hardware_dynamics.unwrap();
    assert_eq!(values[&P::ExpanderThreshold], -44.0);
    assert_eq!(values[&P::ExpanderRatio], 2.0);
    assert_eq!(values[&P::CompressorThreshold], -12.0);
    assert_eq!(values[&P::CompressorMakeup], 6.0);
    for (parameter, value, offset, expected) in [
        (P::ExpanderThreshold, -60.0, 3, vec![0xc4]),
        (P::ExpanderRatio, 2.0625, 4, vec![0x21]),
        (P::ExpanderAttack, 200.0, 5, vec![0xc8, 0]),
        (P::ExpanderRelease, 1000.0, 7, vec![0xe8, 3]),
        (P::ExpanderRange, 60.0, 9, vec![60]),
        (P::CompressorThreshold, -1.0, 11, vec![0xff]),
        (P::CompressorRatio, 20.0, 12, vec![20]),
        (P::CompressorAttack, 300.0, 13, vec![0x2c, 1]),
        (P::CompressorRelease, 1000.0, 15, vec![0xe8, 3]),
        (P::CompressorMakeup, 20.0, 17, vec![20]),
    ] {
        let mut c = config(&bytes);
        c.apply(DeviceSetting::HardwareDsp(parameter, value))
            .unwrap();
        let mut patched = bytes;
        patched[offset..offset + expected.len()].copy_from_slice(&expected);
        assert_eq!(c.as_bytes(), patched, "{parameter:?}");
        assert_eq!(c.state().hardware_dynamics.unwrap()[&parameter], value);
    }
}

#[test]
fn unknown_firmware_or_invalid_observations_refuse_dynamics_without_mutation() {
    let bytes = settings();
    for mut c in [config(&bytes).with_firmware("1.0.14"), config(&[0; 38])] {
        let before = c.clone();
        assert!(c.state().hardware_dynamics.is_none());
        assert!(
            c.apply(DeviceSetting::HardwareDsp(P::CompressorRatio, 4.0))
                .is_err()
        );
        assert_eq!(c, before);
    }
    for parameter in P::ALL {
        let mut c = config(&bytes);
        let before = c.clone();
        assert!(
            c.apply(DeviceSetting::HardwareDsp(parameter, f64::NAN))
                .is_err()
        );
        assert_eq!(c, before);
        let (low, high, _) = parameter.bounds();
        for (requested, expected) in [(-10000.0, low), (10000.0, high)] {
            c.apply(DeviceSetting::HardwareDsp(parameter, requested))
                .unwrap();
            assert_eq!(
                c.state().hardware_dynamics.as_ref().unwrap()[&parameter],
                expected
            );
        }
    }
}
