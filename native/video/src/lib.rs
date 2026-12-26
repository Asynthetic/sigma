//! Probes videos, makes poster frames and plays one stream on macOS, with
//! AVFoundation reading MP4 and QuickTime files, a small reader of our own for
//! Matroska, and VideoToolbox decoding both.
//!
//! [`supported`], [`probe`], [`poster`] and [`working_bytes`] have the shape of
//! `visual-manager-media` and return its types. Every function blocks and may be
//! called from any thread. Nothing is cached or scheduled here.
//!
//! A movie can be many gigabytes. It is never read whole: a poster takes the
//! headers, the index and a few keyframes.
#![cfg(target_os = "macos")]

mod convert;
mod decoder;
mod movie;
pub mod player;
mod poster;
mod source;

use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use objc2::rc::autoreleasepool;
use visual_manager_media as media;

use media::{Details, Origin, Shot, Video};
pub use media::{Fingerprint, MediaError, Pixels};
pub use poster::MAX_DECODED;

/// Most pixels a frame may have, enough for 8K. VideoToolbox decodes no more in
/// hardware, and a file can claim any size.
pub const MAX_FRAME_PIXELS: u64 = 8192 * 4608;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Container {
    /// MP4, M4V and QuickTime.
    Movie,
    Matroska,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    ProRes,
    /// Another code of QuickTime, which macOS may still decode.
    Other(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Primaries {
    Unspecified,
    /// SMPTE C, for 525 lines.
    Bt601,
    /// EBU Tech 3213, for 625 lines.
    Bt601Pal,
    Bt709,
    DisplayP3,
    Bt2020,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transfer {
    Unspecified,
    /// The curve shared by BT.601, BT.709 and SDR BT.2020.
    Bt709,
    Srgb,
    /// SMPTE ST 2084, the curve of HDR10 and most Dolby Vision.
    Pq,
    Hlg,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Matrix {
    Unspecified,
    Bt601,
    Bt709,
    Bt2020,
    Other,
}

/// What the file says about its colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub primaries: Primaries,
    pub transfer: Transfer,
    pub matrix: Matrix,
    /// Black is 0 and not 16. False when the file does not say.
    pub full_range: bool,
}

impl Color {
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, Transfer::Pq | Transfer::Hlg)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Probe {
    /// Size to display, after cropping and rotation and with square pixels.
    pub width: u32,
    pub height: u32,
    /// Size of a decoded frame, before cropping.
    pub coded_width: u32,
    pub coded_height: u32,
    /// Clockwise turn that puts the decoded frame upright: 0, 90, 180 or 270.
    pub rotation: u16,
    pub container: Container,
    pub codec: Codec,
    pub color: Color,
    /// `None` when the file does not say, as in an unfinished recording.
    pub duration: Option<Duration>,
    /// Average or nominal frames per second, if the file says.
    pub frame_rate: Option<f64>,
    pub fingerprint: Fingerprint,
}

/// Whether the extension is one [`probe`] and [`poster`] accept. No I/O.
pub fn supported(path: &Path) -> bool {
    container(path).is_some()
}

fn container(path: &Path) -> Option<Container> {
    let extension = path.extension()?.to_str()?;
    [
        ("mp4", Container::Movie),
        ("mov", Container::Movie),
        ("m4v", Container::Movie),
        ("mkv", Container::Matroska),
    ]
    .into_iter()
    .find(|(known, _)| known.eq_ignore_ascii_case(extension))
    .map(|(_, container)| container)
}

/// Reads size, duration, codec and color without decoding a frame. `cancelled` is
/// checked as in [`poster`].
pub fn probe(path: &Path, cancelled: &AtomicBool) -> Result<Probe, MediaError> {
    reading(path, cancelled, |fingerprint| {
        let stop = || proceed(cancelled).is_err();
        Ok(source::Source::open(path, &stop)?.probe(fingerprint))
    })
}

/// Reads what [`probe`] does, for the user to read.
pub fn details(path: &Path, cancelled: &AtomicBool) -> Result<Details, MediaError> {
    let probe = probe(path, cancelled)?;
    let kind = path.extension().unwrap_or_default().to_string_lossy();
    let kind = match probe.container {
        Container::Matroska => "Matroska",
        Container::Movie if kind.eq_ignore_ascii_case("mov") => "QuickTime",
        Container::Movie => "MPEG-4",
    };
    let codec = match probe.codec {
        Codec::H264 => "H.264".into(),
        Codec::Hevc => "HEVC".into(),
        Codec::Av1 => "AV1".into(),
        Codec::ProRes => "ProRes".into(),
        Codec::Other(code) => {
            let code = code.to_be_bytes();
            match &code {
                b"AVdh" => "DNxHR".into(),
                b"AVdn" => "DNxHD".into(),
                _ if code.iter().all(u8::is_ascii_graphic) => {
                    String::from_utf8_lossy(&code).into_owned()
                }
                _ => "Unknown".into(),
            }
        }
    };
    Ok(Details {
        fingerprint: probe.fingerprint,
        format: format!("{kind} video"),
        width: probe.width,
        height: probe.height,
        origin: Origin::Frame,
        profile: None,
        shot: Shot::default(),
        video: Some(Video {
            codec,
            duration: probe.duration,
            frame_rate: probe.frame_rate,
            is_hdr: probe.color.is_hdr(),
        }),
    })
}

/// Decodes a representative frame, upright, in sRGB, with its longest side at
/// most `max_pixel`. It is never enlarged, and a `max_pixel` of zero counts as
/// one. HDR is mapped to SDR by VideoToolbox.
///
/// Keyframes a tenth into the film and later are tried until one is neither
/// black nor blank. At most [`MAX_DECODED`] frames are decoded. A frame that an
/// edit cut away is never returned.
///
/// `cancelled` is checked between frames and between reads of the Matroska
/// reader. A call into AVFoundation or VideoToolbox cannot be interrupted.
pub fn poster(path: &Path, max_pixel: u32, cancelled: &AtomicBool) -> Result<Pixels, MediaError> {
    reading(path, cancelled, |fingerprint| {
        let mut source = source::Source::open(path, &|| proceed(cancelled).is_err())?;
        let probe = source.probe(fingerprint);
        poster::choose(&mut source, &probe, max_pixel, cancelled)
    })
}

/// Estimates the most memory that [`poster`] uses at once.
pub fn working_bytes(probe: &Probe, max_pixel: u32) -> u64 {
    let coded = u64::from(probe.coded_width) * u64::from(probe.coded_height);
    let (width, height) = poster::fit(probe.width, probe.height, max_pixel);
    let result = 4 * u64::from(width) * u64::from(height);
    // Surfaces of the decoder, up to 16-bit samples, and two results: one from
    // the scaler and one turned upright.
    const SURFACES: u64 = 6;
    const OVERHEAD: u64 = 12 << 20;
    OVERHEAD + SURFACES * coded * 3 + 2 * result
}

/// Runs `work` between two looks at the file and discards the result if it was
/// changed or replaced meanwhile. AVFoundation opens the file itself, so the
/// path is compared and not a descriptor.
fn reading<T>(
    path: &Path,
    cancelled: &AtomicBool,
    work: impl FnOnce(Fingerprint) -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    proceed(cancelled)?;
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let before = media::fingerprint(path)?;
    // The frameworks autorelease objects, which a thread without a pool leaks.
    let result = autoreleasepool(|_| work(before));
    if matches!(result, Err(MediaError::Cancelled)) {
        return result;
    }
    match media::fingerprint(path) {
        Ok(after) if after == before => result,
        _ => Err(MediaError::ChangedWhileReading),
    }
}

fn proceed(cancelled: &AtomicBool) -> Result<(), MediaError> {
    match cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        true => Err(MediaError::Cancelled),
        false => Ok(()),
    }
}
