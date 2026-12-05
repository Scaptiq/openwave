//! Canonical, bounded sound artwork. File ownership and publication belong to
//! the runtime; callers run decoding off the UI/controller thread.
use crate::model::{OperationError, Result};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::Cursor;

pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DIMENSION: u32 = 8192;
pub const MAX_PIXELS: u64 = 16_000_000;
pub const THUMBNAIL_EDGE: u32 = 512;

pub struct Artwork {
    png: Vec<u8>,
    width: u32,
    height: u32,
}
impl Artwork {
    pub fn png(&self) -> &[u8] {
        &self.png
    }
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

fn invalid(error: impl std::fmt::Display) -> OperationError {
    OperationError::invalid(format!("Could not read sound image: {error}"))
}

/// Accept PNG, JPEG, WebP or GIF content, keep its first frame, apply orientation,
/// fit within 512 x 512 without upscaling, and emit an 8-bit RGBA PNG without the
/// original metadata. Checks run between codec operations; they cannot interrupt
/// a decoder mid-operation. Limits bound input/pixels, not wall-clock execution.
pub fn normalize(bytes: &[u8], mut check: impl FnMut() -> Result<()>) -> Result<Artwork> {
    check()?;
    if bytes.is_empty() || bytes.len() > MAX_INPUT_BYTES {
        return Err(OperationError::invalid(
            "Choose a nonempty image no larger than 8 MiB",
        ));
    }
    let format = image::guess_format(bytes).map_err(invalid)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err(OperationError::invalid(
            "Choose a PNG, JPEG, WebP or GIF image",
        ));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(OperationError::invalid(
            "Sound images must contain at most 16 megapixels",
        ));
    }
    let orientation = decoder.orientation().map_err(invalid)?;
    check()?;
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(invalid)?;
    check()?;
    decoded.apply_orientation(orientation);
    let decoded = if decoded.width() > THUMBNAIL_EDGE || decoded.height() > THUMBNAIL_EDGE {
        decoded.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE)
    } else {
        decoded
    };
    check()?;
    let rgba = DynamicImage::ImageRgba8(decoded.to_rgba8());
    let (width, height) = (rgba.width(), rgba.height());
    let mut output = Cursor::new(Vec::new());
    rgba.write_to(&mut output, ImageFormat::Png)
        .map_err(invalid)?;
    check()?;
    Ok(Artwork {
        png: output.into_inner(),
        width,
        height,
    })
}
