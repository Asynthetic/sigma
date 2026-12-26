//! What a file says about its picture, read without decoding it.
//!
//! No large file is read as a whole for this. The start of a file holds what is
//! needed in nearly all of them, and TIFF and RAW files are read in small pieces.
//! What lies elsewhere is reported as missing.

use std::{path::Path, sync::atomic::AtomicBool};

use objc2::rc::autoreleasepool;
use visual_manager_core::details::{Details, Origin, Shot, profile_name};

use crate::{
    Format, HEADER_BYTES, MAX_SOURCE_PIXELS, MediaError, SHARED_BYTES,
    imageio::Source,
    open, previews, proceed, raw, read, supported,
    tiff::{ReadAt, Tiff},
    unavailable, unchanged,
};

const WIDTH: u16 = 256;
const HEIGHT: u16 = 257;
const PROFILE: u16 = 34675;

/// Reads what [`crate::probe`] does and what the camera noted, from at most a few
/// MiB. `cancelled` is checked between reads.
pub fn details(path: &Path, cancelled: &AtomicBool) -> Result<Details, MediaError> {
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    let size = fingerprint.size;
    let result = proceed(cancelled).and_then(|()| {
        if let Some(raw) = previews(path, &file, size)? {
            let (width, height) = raw.shown();
            let turned = |(width, height)| match raw.orientation {
                5..=8 => (height, width),
                _ => (width, height),
            };
            let sensor = Some(raw.image).filter(|image| image.0 > 0 && image.1 > 0);
            let profile = match raw.largest().adobe_rgb {
                true => "Adobe RGB (1998)",
                false => "sRGB",
            };
            return Ok(Details {
                fingerprint,
                format: raw_name(path),
                width,
                height,
                origin: Origin::Embedded {
                    raw: sensor.map(turned),
                },
                profile: Some(profile.into()),
                shot: shot(&file, size)?,
                video: None,
            });
        }
        let mut found = Err(MediaError::Corrupt);
        for limit in [HEADER_BYTES, SHARED_BYTES] {
            std::io::Seek::rewind(&mut file).map_err(unavailable)?;
            let start = read(&mut file, size.min(limit), || proceed(cancelled))?;
            if start.starts_with(b"II*\0") || start.starts_with(b"MM\0*") {
                let (width, height, profile, shot) = tiff(&file, size)?;
                return Ok(Details {
                    fingerprint,
                    format: name(Format::Tiff).into(),
                    width,
                    height,
                    origin: Origin::Image,
                    profile,
                    shot,
                    video: None,
                });
            }
            found = autoreleasepool(|_| {
                let source = Source::new(start)?;
                let header = source.header()?;
                let (shot, profile) = source.notes();
                Ok(Details {
                    fingerprint,
                    format: name(header.format).into(),
                    width: header.width,
                    height: header.height,
                    origin: Origin::Image,
                    profile,
                    shot,
                    video: None,
                })
            });
            // More bytes may have the size.
            if found != Err(MediaError::Corrupt) || size <= limit {
                break;
            }
        }
        found
    });
    if result != Err(MediaError::Cancelled) {
        unchanged(&file, fingerprint)?;
    }
    result
}

fn name(format: Format) -> &'static str {
    match format {
        Format::Jpeg => "JPEG",
        Format::Png => "PNG",
        Format::Tiff => "TIFF",
        Format::Heic => "HEIC",
        Format::Avif => "AVIF",
        Format::Gif => "GIF",
        Format::WebP => "WebP",
        Format::Bmp => "BMP",
        Format::Raw => "RAW",
    }
}

fn raw_name(path: &Path) -> String {
    let kind = path.extension().unwrap_or_default().to_string_lossy();
    format!("{} RAW", kind.to_uppercase())
}

/// The camera's notes in a RAW or TIFF file.
fn shot(file: &dyn ReadAt, size: u64) -> Result<Shot, MediaError> {
    let Some((mut tiff, _)) = Tiff::open(file, size)? else {
        return Ok(Shot::default());
    };
    let mut failed = None;
    let shot = Shot::read(&mut |at, length| match tiff.bytes(at, length) {
        Ok(bytes) => Some(bytes.to_vec()),
        Err(error) => {
            // What is damaged is left out, but a disk that fails is no gap.
            if error != MediaError::Corrupt {
                failed.get_or_insert(error);
            }
            None
        }
    });
    failed.map_or(Ok(shot), Err)
}

type Tagged = (u32, u32, Option<String>, Shot);

/// The size, upright, the name of the profile and the notes of a TIFF file.
fn tiff(file: &dyn ReadAt, size: u64) -> Result<Tagged, MediaError> {
    let (mut tiff, first) = Tiff::open(file, size)?.ok_or(MediaError::Unsupported)?;
    let main = tiff.directory(first)?;
    let mut side = |tag| match raw::first_integer(&mut tiff, main.get(tag))? {
        Some(side @ 1..) => Ok(side),
        _ => Err(MediaError::Corrupt),
    };
    let (width, height) = (side(WIDTH)?, side(HEIGHT)?);
    if u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return Err(MediaError::TooLarge);
    }
    let profile = main.get(PROFILE).map(|entry| tiff.data(entry)).transpose();
    let profile = raw::known(profile)?
        .flatten()
        .and_then(|p| profile_name(&p));
    let shot = {
        let mut bytes = |at, length| tiff.bytes(at, length).ok().map(<[u8]>::to_vec);
        Shot::read(&mut bytes)
    };
    let (width, height) = match shot.orientation {
        Some(5..=8) => (height, width),
        _ => (width, height),
    };
    Ok((width, height, profile, shot))
}
