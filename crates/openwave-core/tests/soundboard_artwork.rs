use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use openwave_core::{model::OperationError, soundboard::artwork::*};
use std::io::Cursor;

fn png(width: u32, height: u32) -> Vec<u8> {
    let pixels = RgbaImage::from_pixel(width, height, Rgba([40, 100, 160, 128]));
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(pixels)
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

#[test]
fn artwork_preserves_transparency_and_fits_without_upscaling() {
    let original = png(3, 2);
    let preserved = original.clone();
    let icon = normalize(&original, || Ok(())).unwrap();
    assert_eq!(original, preserved);
    assert_eq!(icon.dimensions(), (3, 2));
    let decoded = image::load_from_memory(icon.png()).unwrap().to_rgba8();
    assert_eq!(decoded.get_pixel(1, 1).0, [40, 100, 160, 128]);
    let large = normalize(&png(1024, 256), || Ok(())).unwrap();
    assert_eq!(large.dimensions(), (512, 128));
    assert_eq!(
        normalize(large.png(), || Ok(())).unwrap().png(),
        large.png()
    );
}

#[test]
fn artwork_rejects_bad_input_and_cancellation_without_partial_output() {
    for bytes in [&[][..], b"not an image", &vec![0; MAX_INPUT_BYTES + 1]] {
        assert!(normalize(bytes, || Ok(())).is_err());
    }
    let valid = png(5, 5);
    assert!(normalize(&valid[..valid.len() / 2], || Ok(())).is_err());
    assert!(normalize(&png(MAX_DIMENSION + 1, 1), || Ok(())).is_err());
    let mut checks = 0;
    assert!(
        normalize(&valid, || {
            checks += 1;
            if checks == 3 {
                Err(OperationError::unavailable("cancelled"))
            } else {
                Ok(())
            }
        })
        .is_err()
    );
    assert_eq!(checks, 3);
}

#[test]
fn artwork_accepts_supported_codecs_and_applies_jpeg_orientation() {
    let input = image::load_from_memory(&png(4, 2)).unwrap();
    for format in [ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Gif] {
        let mut encoded = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(input.to_rgb8())
            .write_to(&mut encoded, format)
            .unwrap();
        assert_eq!(
            normalize(encoded.get_ref(), || Ok(()))
                .unwrap()
                .dimensions(),
            (4, 2)
        );
        if format == ImageFormat::Jpeg {
            // EXIF orientation 6: rotate 90 degrees clockwise. Metadata should
            // affect pixels, then disappear from the canonical thumbnail.
            let exif = [
                b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0,
                1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ];
            let jpeg = encoded.into_inner();
            let mut oriented = jpeg[..2].to_vec();
            oriented.extend_from_slice(&[0xff, 0xe1, 0, (exif.len() + 2) as u8]);
            oriented.extend_from_slice(&exif);
            oriented.extend_from_slice(&jpeg[2..]);
            let icon = normalize(&oriented, || Ok(())).unwrap();
            assert_eq!(icon.dimensions(), (2, 4));
            assert!(!icon.png().windows(4).any(|bytes| bytes == b"eXIf"));
        }
    }
}
