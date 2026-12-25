//! JPEG with libjpeg-turbo, which shrinks by up to eight while it decodes.

use image::metadata::Orientation;
use turbojpeg::{Colorspace, Decompressor, PixelFormat, ScalingFactor};

use crate::{MediaError, shrink::Shrink};

/// More scans than any encoder writes. Every scan of a progressive file visits
/// all pixels, so a small file could otherwise keep a thread busy for minutes.
const MAX_SCANS: u32 = 100;

/// What the segments before the pixels say.
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub progressive: bool,
    pub orientation: Orientation,
    /// The ICC profile, unless parts of it are missing.
    pub profile: Option<Vec<u8>>,
}

/// Reads the segments up to the first scan. [`MediaError::Corrupt`] when
/// `bytes` end before it, which more bytes may cure.
pub fn header(bytes: &[u8]) -> Result<Header, MediaError> {
    let mut frame = None;
    let mut orientation = Orientation::NoTransforms;
    let mut parts: Vec<(u8, u8, &[u8])> = Vec::new();
    let mut at = 2;
    loop {
        let (marker, segment, next) = segment(bytes, at).ok_or(MediaError::Corrupt)?;
        match marker {
            // Start of scan or end of image.
            0xda | 0xd9 => break,
            // Every start of frame, but not the tables in the same range.
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                let &[_, h1, h0, w1, w0, ..] = segment else {
                    return Err(MediaError::Corrupt);
                };
                let size = |high, low| u32::from(u16::from_be_bytes([high, low]));
                let progressive = matches!(marker, 0xc2 | 0xc6 | 0xca | 0xce);
                frame = Some((size(w1, w0), size(h1, h0), progressive));
            }
            0xe1 => {
                if let Some(exif) = segment.strip_prefix(b"Exif\0\0")
                    && let Some(found) = Orientation::from_exif_chunk(exif)
                {
                    orientation = found;
                }
            }
            0xe2 => {
                if let Some([index, count, part @ ..]) = segment.strip_prefix(b"ICC_PROFILE\0") {
                    parts.push((*index, *count, part));
                }
            }
            _ => {}
        }
        at = next;
    }
    // A height of zero is allowed by the standard and used by nobody.
    let (width, height, progressive) = frame
        .filter(|(width, height, _)| *width > 0 && *height > 0)
        .ok_or(MediaError::Corrupt)?;
    parts.sort_by_key(|(index, ..)| *index);
    let expected = parts.iter().zip(1..).all(|((index, ..), at)| *index == at);
    let whole = expected
        && parts
            .first()
            .is_some_and(|p| usize::from(p.1) == parts.len());
    Ok(Header {
        width,
        height,
        progressive,
        orientation,
        profile: whole.then(|| parts.iter().flat_map(|(.., part)| *part).copied().collect()),
    })
}

/// The marker at or after `at`, its contents, and where the next one may be.
fn segment(bytes: &[u8], mut at: usize) -> Option<(u8, &[u8], usize)> {
    loop {
        at += bytes.get(at..)?.iter().position(|byte| *byte == 0xff)? + 1;
        match *bytes.get(at)? {
            0xff => {} // Fill.
            0x00 | 0x01 | 0xd0..=0xd8 => at += 1,
            marker @ 0xd9 => return Some((marker, &[], at + 1)),
            marker => {
                let length = bytes.get(at + 1..at + 3)?;
                let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
                let end = at + 1 + length;
                return Some((marker, bytes.get(at + 3..end)?, end));
            }
        }
    }
}

/// Whether the end marker of the first image is there. The decoder only warns
/// about a missing end, as it does about harmless oddities of cameras. Looking
/// for it here tells the two apart. Cameras append data after it.
pub fn is_complete(bytes: &[u8]) -> bool {
    let mut at = 2;
    while !bytes.ends_with(&[0xff, 0xd9]) {
        match segment(bytes, at) {
            Some((0xd9, ..)) => return true,
            Some((_, _, next)) => at = next,
            None => return false,
        }
    }
    true
}

/// The power of two to shrink by while decoding, so that the longest side stays
/// at least `side`. The other steps the library offers are much slower.
pub fn reduction(longest: u32, side: u32) -> u32 {
    let enough = |by: &u32| longest / by >= side;
    [8, 4, 2].into_iter().find(enough).unwrap_or(1)
}

/// Decodes to `result` pixels of RGBA, before orientation and color conversion.
pub fn decode(bytes: &[u8], header: &Header, result: (u32, u32)) -> Result<Vec<u8>, MediaError> {
    let failed = |_: turbojpeg::Error| MediaError::Corrupt;
    let mut decoder = Decompressor::new().map_err(failed)?;
    decoder.set_accept_warnings(true);
    decoder.set_scan_limit(MAX_SCANS).map_err(failed)?;
    let found = decoder.read_header(bytes).map_err(failed)?;
    let expected = (header.width as usize, header.height as usize);
    if (found.width, found.height) != expected {
        return Err(MediaError::Corrupt);
    }
    let by = match found.is_lossless {
        true => 1,
        false => reduction(header.width.max(header.height), result.0.max(result.1)),
    };
    let factor = ScalingFactor::new(1, by as usize);
    decoder.set_scaling_factor(factor).map_err(failed)?;
    let shrunk = found.scaled(factor);
    // CMYK has four channels too, so both share a buffer size.
    let inks = matches!(found.colorspace, Colorspace::CMYK | Colorspace::YCCK);
    let mut pixels = vec![0; shrunk.width * shrunk.height * 4];
    let image = turbojpeg::Image {
        pixels: pixels.as_mut_slice(),
        width: shrunk.width,
        pitch: shrunk.width * 4,
        height: shrunk.height,
        format: match inks {
            true => PixelFormat::CMYK,
            false => PixelFormat::RGBA,
        },
    };
    decoder.decompress(bytes, image).map_err(failed)?;
    if inks {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            // Stored inverted, as Adobe's applications do: 255 is no ink.
            let [c, m, y, k] = pixel.map(u16::from);
            *pixel = [c, m, y, 255].map(|ink| (ink * k / 255) as u8);
            pixel[3] = 255;
        }
    }
    let size = (shrunk.width as u32, shrunk.height as u32);
    if size == result {
        return Ok(pixels);
    }
    let mut shrink = Shrink::new(size, result, false);
    pixels
        .chunks(shrunk.width * 4)
        .for_each(|row| shrink.push(row));
    shrink.finish().ok_or(MediaError::Corrupt)
}
