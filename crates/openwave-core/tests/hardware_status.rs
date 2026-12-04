use openwave_core::{
    hardware_status::{decode, supported},
    profiles::ProfileId,
};

#[test]
fn status_preserves_wire_values_and_ignores_reserved_flags() {
    for flags in 0..=u8::MAX {
        let mut bytes = [0xff; 17];
        bytes[0] = flags;
        bytes[14] = flags;
        bytes[10..14].copy_from_slice(&48000u32.to_le_bytes());
        bytes[15..17].copy_from_slice(&373u16.to_le_bytes());
        let status = decode(&bytes).unwrap();
        assert_eq!(status.microphone_connected, flags & 1 != 0);
        assert_eq!(status.headphones_connected, flags & 2 != 0);
        assert_eq!(status.storing_settings, flags & 1 != 0);
        assert_eq!(status.sample_rate_hz, 48000);
        assert_eq!(status.microphone_detection_raw, 373);
    }
    for length in 0..=34 {
        assert_eq!(decode(&vec![0; length]).is_ok(), length == 17);
    }
}

#[test]
fn status_gate_does_not_infer_support_from_related_models() {
    for firmware in ["1.0.15", "1.0.16", "1.1.0"] {
        assert!(supported(ProfileId::WaveXlrMk2, firmware));
        assert!(!supported(ProfileId::XlrDockMk2, firmware));
        assert!(!supported(ProfileId::Wave3, firmware));
    }
    for firmware in [
        "",
        "Unavailable",
        "1.0.14",
        "2.0.0",
        "1.0",
        "1.0.15.0",
        "1.256.15",
    ] {
        assert!(!supported(ProfileId::WaveXlrMk2, firmware));
    }
}
