//! Picks one frame that represents a video and turns it into pixels.

use std::{slice, sync::atomic::AtomicBool};

use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA,
};

use crate::{
    MediaError, Pixels, Probe,
    convert::{self, Converter},
    decoder::{Decoder, Layout},
    proceed,
    source::{Source, turned},
};

/// Keyframes to try, as parts of the duration. Films start with a black screen
/// and logos, and end with credits.
const PLACES: [f64; 5] = [0.1, 0.25, 0.4, 0.6, 0.0];
/// Frames decoded in a row when no keyframe is of use, as in a short clip that
/// fades in from its only one.
const MAX_RUN: usize = 64;
/// Most frames that are decoded for a poster.
pub const MAX_DECODED: usize = PLACES.len() + MAX_RUN;

/// The size after shrinking to a longest side of `max_pixel`.
pub fn fit(width: u32, height: u32, max_pixel: u32) -> (u32, u32) {
    let longest = width.max(height).max(1);
    let side = max_pixel.clamp(1, longest);
    let scale = |value: u32| {
        ((u64::from(value) * u64::from(side) + u64::from(longest) / 2) / u64::from(longest)).max(1)
            as u32
    };
    (scale(width), scale(height))
}

pub fn choose(
    source: &mut Source,
    probe: &Probe,
    max_pixel: u32,
    cancelled: &AtomicBool,
) -> Result<Pixels, MediaError> {
    let stop = || proceed(cancelled).is_err();
    let decoder = Decoder::new(&source.format, probe.color.full_range, Layout::Native)?;
    let converter = Converter::new(probe.color)?;
    let upright = fit(probe.width, probe.height, max_pixel);
    let (width, height) = turned(upright, probe.rotation);
    let target = convert::buffer(width, height, kCVPixelFormatType_32BGRA)?;

    let mut best: Option<(u32, Vec<u8>)> = None;
    let mut consider = |frame: &CVPixelBuffer, shown: bool| {
        converter.run(frame, &target)?;
        let picture = read(&target, probe.rotation)?;
        let interest = if shown { interest(&picture) } else { 0 };
        if best.as_ref().is_none_or(|(most, _)| interest > *most) {
            best = Some((interest, picture));
        }
        Ok::<_, MediaError>(interest >= ENOUGH)
    };

    let length = probe
        .duration
        .map_or(0, |duration| duration.as_nanos() as i64);
    let (mut tried, mut problem, mut done) = (Vec::new(), None, false);
    for place in PLACES {
        proceed(cancelled)?;
        // One damaged place does not spoil the others.
        let result = (|| {
            source.seek((length as f64 * place) as i64, &stop)?;
            let Some(sample) = source.next(&stop)? else {
                return Ok(false);
            };
            if tried.contains(&sample.pts_ns) {
                return Ok(false);
            }
            tried.push(sample.pts_ns);
            decoder.decode(&sample, false)?;
            decoder.wait()?;
            match decoder.take().pop() {
                Some(frame) => consider(&frame.buffer, source.shows(frame.pts_ns)),
                None => Ok(false),
            }
        })();
        match result {
            Ok(true) => {
                done = true;
                break;
            }
            Ok(false) => {}
            Err(error @ (MediaError::Cancelled | MediaError::Unavailable(_))) => return Err(error),
            Err(error) => problem = Some(error),
        }
    }
    if !done {
        let run = (|| {
            source.seek(0, &stop)?;
            for _ in 0..MAX_RUN {
                proceed(cancelled)?;
                let Some(sample) = source.next(&stop)? else {
                    break;
                };
                decoder.decode(&sample, false)?;
                decoder.wait()?;
                for frame in decoder.take() {
                    if consider(&frame.buffer, source.shows(frame.pts_ns))? {
                        return Ok(());
                    }
                }
            }
            Ok(())
        })();
        match run {
            Err(error @ (MediaError::Cancelled | MediaError::Unavailable(_))) => return Err(error),
            Err(error) => problem = Some(error),
            Ok(()) => {}
        }
    }
    let (_, bgra) = best.ok_or(problem.unwrap_or(MediaError::Corrupt))?;
    Ok(Pixels {
        width: upright.0,
        height: upright.1,
        bgra,
        fingerprint: probe.fingerprint,
    })
}

/// A picture with this much contrast is shown without looking further.
const ENOUGH: u32 = 12;

/// The standard deviation of the brightness, or zero for a picture that is
/// almost black.
fn interest(bgra: &[u8]) -> u32 {
    let pixels = bgra.as_chunks::<4>().0;
    let step = (pixels.len() / 4096).max(1);
    let (mut count, mut sum, mut squares) = (0_u64, 0_u64, 0_u64);
    for [blue, green, red, _] in pixels.iter().step_by(step) {
        let light = (u64::from(*blue) + 5 * u64::from(*green) + 2 * u64::from(*red)) / 8;
        count += 1;
        sum += light;
        squares += light * light;
    }
    let mean = sum / count.max(1);
    let variance = (squares / count.max(1)).saturating_sub(mean * mean);
    match mean {
        0..12 => 0,
        _ => variance.isqrt() as u32,
    }
}

/// Copies the pixels out in tight rows, turned clockwise.
fn read(buffer: &CVPixelBuffer, rotation: u16) -> Result<Vec<u8>, MediaError> {
    let (width, height) = (
        objc2_core_video::CVPixelBufferGetWidth(buffer),
        objc2_core_video::CVPixelBufferGetHeight(buffer),
    );
    // SAFETY: the memory is only read while it is locked, and has `height` rows of
    // `stride` bytes.
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return Err(MediaError::Corrupt);
        }
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
        let bytes = slice::from_raw_parts(base, stride * height);
        let result = upright(bytes, stride, width, height, rotation);
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        Ok(result)
    }
}

fn upright(bytes: &[u8], stride: usize, width: usize, height: usize, rotation: u16) -> Vec<u8> {
    let mut result = Vec::with_capacity(width * height * 4);
    let mut push = |x: usize, y: usize| {
        let at = y * stride + x * 4;
        result.extend_from_slice(&bytes[at..at + 3]);
        // Video is opaque, whatever the scaler left here.
        result.push(255);
    };
    match rotation {
        90 => (0..width).for_each(|x| (0..height).rev().for_each(|y| push(x, y))),
        180 => (0..height)
            .rev()
            .for_each(|y| (0..width).rev().for_each(|x| push(x, y))),
        270 => (0..width)
            .rev()
            .for_each(|x| (0..height).for_each(|y| push(x, y))),
        _ => (0..height).for_each(|y| (0..width).for_each(|x| push(x, y))),
    }
    result
}
