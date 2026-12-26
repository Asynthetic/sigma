//! PNG with the `png` crate, row by row.

use std::io::Cursor;

use image::metadata::Orientation;
use png::{ColorType, Decoder, DecodingError, Limits, Reader, Transformations};

use crate::{MediaError, shrink::Shrink};

/// For chunks such as the color profile. Pixels are not counted.
const MAX_CHUNK_BYTES: usize = 32 << 20;

/// What the chunks before the pixels say.
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub interlaced: bool,
    pub orientation: Orientation,
    pub exif: Option<Vec<u8>>,
    pub profile: Option<Vec<u8>>,
}

fn reader(bytes: &[u8]) -> Result<Reader<Cursor<&[u8]>>, MediaError> {
    let limits = Limits {
        bytes: MAX_CHUNK_BYTES,
    };
    let mut decoder = Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(Transformations::normalize_to_color8());
    decoder.set_ignore_text_chunk(true);
    decoder.read_info().map_err(failed)
}

fn failed(error: DecodingError) -> MediaError {
    match error {
        DecodingError::LimitsExceeded => MediaError::TooLarge,
        _ => MediaError::Corrupt,
    }
}

/// Reads the chunks up to the pixels. [`MediaError::Corrupt`] when `bytes` end
/// before them, which more bytes may cure.
pub fn header(bytes: &[u8]) -> Result<Header, MediaError> {
    let reader = reader(bytes)?;
    let info = reader.info();
    let exif = info.exif_metadata.as_deref();
    Ok(Header {
        width: info.width,
        height: info.height,
        has_alpha: matches!(
            reader.output_color_type().0,
            ColorType::Rgba | ColorType::GrayscaleAlpha
        ),
        interlaced: info.interlaced,
        orientation: exif
            .and_then(Orientation::from_exif_chunk)
            .unwrap_or(Orientation::NoTransforms),
        exif: exif.map(<[u8]>::to_vec),
        profile: info.icc_profile.as_ref().map(|profile| profile.to_vec()),
    })
}

/// Whether the chunks reach `IEND`.
pub fn is_complete(bytes: &[u8]) -> bool {
    let mut at = 8;
    loop {
        let Some(&[a, b, c, d, ref kind @ ..]) = bytes.get(at..at + 8) else {
            return false;
        };
        if kind == b"IEND" {
            return true;
        }
        at += 12 + u32::from_be_bytes([a, b, c, d]) as usize;
    }
}

/// Decodes to `result` pixels of straight RGBA, before orientation and color
/// conversion. `proceed` is asked before every row.
pub fn decode(
    bytes: &[u8],
    result: (u32, u32),
    proceed: impl Fn() -> Result<(), MediaError>,
) -> Result<Vec<u8>, MediaError> {
    let mut reader = reader(bytes)?;
    let color = reader.output_color_type().0;
    let channels = color.samples();
    let has_alpha = matches!(color, ColorType::Rgba | ColorType::GrayscaleAlpha);
    let (width, height) = (reader.info().width, reader.info().height);
    let mut shrink = Shrink::new((width, height), result, has_alpha);
    let mut rgba = vec![255; width as usize * 4];
    let mut push = |row: &[u8]| {
        for (to, from) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(row.chunks_exact(channels))
        {
            *to = match *from {
                [gray] => [gray, gray, gray, 255],
                [gray, alpha] => [gray, gray, gray, alpha],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a] => [r, g, b, a],
                _ => unreachable!("a pixel has one to four channels"),
            };
        }
        shrink.push(&rgba);
    };
    if reader.info().interlaced {
        // Its passes are spread over the whole image.
        proceed()?;
        let mut pixels = vec![0; reader.output_buffer_size().ok_or(MediaError::TooLarge)?];
        reader.next_frame(&mut pixels).map_err(failed)?;
        for row in pixels.chunks_exact(width as usize * channels) {
            proceed()?;
            push(row);
        }
    } else {
        while let Some(row) = reader.next_row().map_err(failed)? {
            proceed()?;
            push(row.data());
        }
    }
    shrink.finish().ok_or(MediaError::Corrupt)
}
