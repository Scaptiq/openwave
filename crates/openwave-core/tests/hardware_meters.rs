use openwave_core::hardware_meters::{LENGTH, decode};

#[test]
fn independent_channels_dynamics_and_reserved_bytes() {
    let mut bytes = std::array::from_fn::<_, LENGTH, _>(|i| i as u8 * 4);
    let meters = decode(&bytes).unwrap();
    assert_eq!(meters.input.left_dbfs, Some(0.0));
    assert_eq!(meters.input.right_dbfs, Some(-1.0));
    assert_eq!(meters.headphones.left_dbfs, Some(-2.0));
    assert_eq!(meters.headphones.right_dbfs, Some(-3.0));
    assert_eq!(meters.usb.left_dbfs, Some(-4.0));
    assert_eq!(meters.usb.right_dbfs, Some(-5.0));
    assert_eq!(meters.expander.reduction_db, 8.0);
    assert_eq!(meters.expander.detector_dbfs, Some(-9.0));
    assert_eq!(meters.expander.output_dbfs, Some(-10.0));
    assert_eq!(meters.compressor.reduction_db, 11.0);
    assert_eq!(meters.compressor.detector_dbfs, Some(-12.0));
    assert_eq!(meters.compressor.output_dbfs, Some(-13.0));
    assert_eq!(meters.processed.left_dbfs, Some(-15.0));
    assert_eq!(meters.processed.right_dbfs, Some(-16.0));
    assert_eq!(meters.after_insert.left_dbfs, Some(-17.0));
    assert_eq!(meters.after_insert.right_dbfs, Some(-18.0));
    assert_eq!(meters.monitor.left_dbfs, Some(-19.0));
    assert_eq!(meters.monitor.right_dbfs, Some(-20.0));
    for value in 0..=255 {
        for offset in [6, 7, 14] {
            bytes[offset] = value;
        }
        assert_eq!(decode(&bytes).unwrap(), meters);
    }
}

#[test]
fn level_floor_is_distinct_from_failed_read_and_reduction_uses_full_range() {
    for value in 0..=255 {
        let meters = decode(&[value; LENGTH]).unwrap();
        let expected = (value < 240).then_some(-f32::from(value) / 4.0);
        assert_eq!(meters.input.left_dbfs, expected);
        assert_eq!(meters.compressor.output_dbfs, expected);
        assert_eq!(meters.expander.reduction_db, f32::from(value) / 4.0);
    }
    for length in 0..=42 {
        assert_eq!(decode(&vec![0; length]).is_ok(), length == LENGTH);
    }
}
