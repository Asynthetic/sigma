//! Detects truncated files.
//!
//! ImageIO reports a source that lost its end as complete and fills the missing
//! part of the image, so the structure is checked here. This finds missing
//! bytes, not altered ones. A GIF needs no check, because ImageIO rejects one
//! whose first frame is cut short.

use crate::Format;

/// Whether `bytes` reach the end of the image their structure declares.
pub fn is_complete(format: Format, bytes: &[u8]) -> bool {
    match format {
        Format::Jpeg => jpeg(bytes),
        Format::Png => png(bytes).is_some(),
        Format::Tiff => tiff(bytes).unwrap_or(false),
        Format::Heic | Format::Avif => iso_media(bytes),
        Format::WebP => number(bytes, 4, 4, false).is_some_and(|size| fits(bytes, 8, size)),
        Format::Bmp => number(bytes, 2, 4, false).is_some_and(|size| fits(bytes, 0, size)),
        // Its embedded JPEG is checked instead.
        Format::Gif | Format::Raw => true,
    }
}

pub fn number(bytes: &[u8], at: usize, size: usize, big_endian: bool) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(size)?)?;
    let join = |value, byte: &u8| value << 8 | u64::from(*byte);
    Some(match big_endian {
        true => bytes.iter().fold(0, join),
        false => bytes.iter().rev().fold(0, join),
    })
}

fn fits(bytes: &[u8], start: u64, size: u64) -> bool {
    start
        .checked_add(size)
        .is_some_and(|end| end <= bytes.len() as u64)
}

/// Looks for the end marker of the first image. Cameras append data after it.
fn jpeg(bytes: &[u8]) -> bool {
    if bytes.ends_with(&[0xff, 0xd9]) {
        return true;
    }
    let mut at = 2;
    loop {
        let Some(next) = bytes
            .get(at..)
            .and_then(|rest| rest.iter().position(|b| *b == 0xff))
        else {
            return false;
        };
        at += next + 1;
        match bytes.get(at) {
            None => return false,
            Some(0xd9) => return true,
            // Fill, an escaped 0xff in entropy-coded data, or a marker without
            // a segment.
            Some(0xff) => {}
            Some(0x00 | 0x01 | 0xd0..=0xd8) => at += 1,
            Some(_) => match number(bytes, at + 1, 2, true) {
                Some(length) => at += 1 + length as usize,
                None => return false,
            },
        }
    }
}

/// Walks the chunks to `IEND`.
fn png(bytes: &[u8]) -> Option<()> {
    let mut at = 8;
    while bytes.get(at + 4..at + 8)? != b"IEND" {
        at += 12 + number(bytes, at, 4, true)? as usize;
    }
    Some(())
}

/// Checks that the metadata and media boxes of HEIC and AVIF fit.
fn iso_media(bytes: &[u8]) -> bool {
    let mut at = 0;
    let mut has_pixels = false;
    while let Some(kind) = bytes.get(at + 4..at + 8) {
        let size = match number(bytes, at, 4, true) {
            // Extends to the end of the file.
            Some(0) => return has_pixels || kind == b"mdat",
            Some(1) => number(bytes, at + 8, 8, true),
            size => size,
        };
        let Some(size) = size.filter(|size| *size >= 8 && fits(bytes, at as u64, *size)) else {
            // Whatever a camera appends after the image need not be a box.
            return has_pixels && !matches!(kind, b"ftyp" | b"meta" | b"mdat");
        };
        let end = at + size as usize;
        // Small images may be stored inside the metadata instead.
        let within = || bytes[at..end].windows(4).any(|kind| kind == b"idat");
        has_pixels |= kind == b"mdat" || (kind == b"meta" && within());
        at = end;
    }
    has_pixels
}

/// Checks that everything the first directory refers to fits: strips or tiles,
/// and metadata such as the color profile. BigTIFF is assumed complete.
fn tiff(bytes: &[u8]) -> Option<bool> {
    const OFFSETS: [u64; 2] = [273, 324]; // Of strips and of tiles.
    const SIZES: [u64; 2] = [279, 325];

    let big_endian = bytes.starts_with(b"MM");
    let number = |at: usize, size| number(bytes, at, size, big_endian);
    if number(2, 2)? != 42 {
        return Some(true);
    }
    let directory = number(4, 4)? as usize;
    // The position, element size and count of the two arrays.
    let (mut offsets, mut sizes) = ((0, 0, 0), (0, 0, 0));
    for index in 0..number(directory, 2)? as usize {
        let entry = directory + 2 + index * 12;
        let size = match number(entry + 2, 2)? {
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => 1,
        };
        let count = number(entry + 4, 4)?;
        let at = match count * size {
            ..=4 => entry as u64 + 8,
            _ => number(entry + 8, 4)?,
        };
        if !fits(bytes, at, count * size) {
            return Some(false);
        }
        let array = (at as usize, size as usize, count as usize);
        match number(entry, 2)? {
            tag if OFFSETS.contains(&tag) => offsets = array,
            tag if SIZES.contains(&tag) => sizes = array,
            _ => {}
        }
    }
    let value = |(at, size, _): (usize, usize, usize), index| number(at + index * size, size);
    for index in 0..offsets.2.min(sizes.2) {
        if !fits(bytes, value(offsets, index)?, value(sizes, index)?) {
            return Some(false);
        }
    }
    Some(true)
}
