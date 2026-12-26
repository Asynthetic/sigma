//! Probes and decodes still images on Linux: JPEG with libjpeg-turbo and PNG
//! with the `png` crate.
//!
//! Presents the same functions and types as `visual-manager-media`, which uses
//! Apple's ImageIO, so the app uses either under one name. Every function blocks
//! and may be called from any thread. Nothing is cached or scheduled here, so
//! concurrency and memory use are the caller's to bound.
//!
//! The file is read from one descriptor into memory before a decoder sees it.
//! Touching a memory map raises `SIGBUS` when another process truncates the file
//! or its volume disappears.
#![cfg(target_os = "linux")]

mod color;
mod jpeg;
mod png;
mod shrink;

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{
        Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use image::{DynamicImage, RgbaImage, metadata::Orientation};
use visual_manager_core::details::{exif_in_jpeg, profile_name};
pub use visual_manager_core::{
    details::{Details, Origin, Shot, Video},
    identity::Fingerprint,
};

/// Largest file that is read.
pub const MAX_ENCODED_BYTES: u64 = 256 * 1024 * 1024;
/// Most pixels an image may declare, enough for a 102 megapixel camera.
pub const MAX_SOURCE_PIXELS: u64 = 128 * 1024 * 1024;
/// What [`probe`] reads before it falls back to the whole file.
const HEADER_BYTES: u64 = 256 * 1024;
/// Larger files are read whole by one [`probe`] at a time.
const SHARED_BYTES: u64 = 4 * 1024 * 1024;
/// Cancellation is checked between reads of this size.
const READ_BYTES: u64 = 4 * 1024 * 1024;

/// The encoding found in the file, whatever its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Jpeg,
    Png,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Size after orientation, as [`decode`] presents it.
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// The encoding has an alpha channel, which may still be opaque throughout.
    pub has_alpha: bool,
    /// An interlaced PNG or a progressive JPEG, which has to be in memory as a
    /// whole while it is decoded.
    pub interlaced: bool,
    pub fingerprint: Fingerprint,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    /// Tight rows, top first, of 8-bit sRGB blue, green, red and alpha. Color is
    /// not premultiplied, because GPUI's sprite pipeline multiplies by alpha.
    pub bgra: Vec<u8>,
    pub fingerprint: Fingerprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaError {
    /// The file cannot be opened or read now. It may be later.
    Unavailable(io::ErrorKind),
    /// Not a regular file, or not in a supported [`Format`]. Links are not
    /// followed.
    Unsupported,
    /// A supported format that is empty, truncated or cannot be decoded. Damage
    /// that still decodes, such as altered pixel data, is not detected.
    Corrupt,
    /// Over [`MAX_ENCODED_BYTES`] or [`MAX_SOURCE_PIXELS`].
    TooLarge,
    /// The file changed during the call, so its result was discarded.
    ChangedWhileReading,
    Cancelled,
}

/// Whether the extension is one [`probe`] and [`decode`] accept. No I/O.
pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["jpg", "jpeg", "png"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// Reads the current revision of a regular file.
pub fn fingerprint(path: &Path) -> Result<Fingerprint, MediaError> {
    open(path).map(|(_, fingerprint)| fingerprint)
}

/// Reads size and format without decoding pixels.
///
/// Usually only the start of the file is read, so truncation goes unnoticed
/// until [`decode`]. Large files that have to be read whole take turns, because
/// nobody can tell how much memory a probe needs before it has run.
///
/// `cancelled` is checked between reads and while waiting for a turn.
pub fn probe(path: &Path, cancelled: &AtomicBool) -> Result<Probe, MediaError> {
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    let header = read_header(&mut file, fingerprint.size, cancelled);
    if !matches!(header, Err(MediaError::Cancelled)) {
        unchanged(&file, fingerprint)?;
    }
    header.map(|header| {
        let (width, height) = oriented(header.size(), header.orientation());
        Probe {
            width,
            height,
            format: header.format(),
            has_alpha: matches!(&header, Header::Png(png) if png.has_alpha),
            interlaced: match &header {
                Header::Jpeg(jpeg) => jpeg.progressive,
                Header::Png(png) => png.interlaced,
            },
            fingerprint,
        }
    })
}

/// Reads what [`probe`] does and what the camera noted, from at most the first few
/// MiB. `cancelled` is checked between reads.
pub fn details(path: &Path, cancelled: &AtomicBool) -> Result<Details, MediaError> {
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    let result = read_details(&mut file, fingerprint, cancelled);
    if !matches!(result, Err(MediaError::Cancelled)) {
        unchanged(&file, fingerprint)?;
    }
    result
}

fn read_details(
    file: &mut File,
    fingerprint: Fingerprint,
    cancelled: &AtomicBool,
) -> Result<Details, MediaError> {
    let size = fingerprint.size;
    let mut found = Err(MediaError::Corrupt);
    for limit in [HEADER_BYTES, SHARED_BYTES] {
        file.rewind().map_err(unavailable)?;
        let start = read(file, size.min(limit), || proceed(cancelled))?;
        found = Header::new(&start).map(|header| {
            let (width, height) = oriented(header.size(), header.orientation());
            let (format, exif) = match &header {
                Header::Jpeg(_) => ("JPEG", exif_in_jpeg(&start)),
                Header::Png(png) => ("PNG", png.exif.as_deref()),
            };
            Details {
                fingerprint,
                format: format.into(),
                width,
                height,
                origin: Origin::Image,
                profile: header.profile().and_then(profile_name),
                shot: exif.map(Shot::parse).unwrap_or_default(),
                video: None,
            }
        });
        // More bytes may have the size.
        if !matches!(found, Err(MediaError::Corrupt)) || size <= limit {
            break;
        }
    }
    found
}

/// Decodes the image, oriented for display and converted to sRGB, with its
/// longest side at most `max_pixel`. It is never enlarged, and a `max_pixel` of
/// zero counts as one.
///
/// `cancelled` is checked before opening, between reads, before every row of a
/// PNG, and before and after decoding a JPEG. A system call or JPEG decode in
/// progress cannot be interrupted; its result is discarded afterwards.
pub fn decode(path: &Path, max_pixel: u32, cancelled: &AtomicBool) -> Result<Pixels, MediaError> {
    decode_observed(path, max_pixel, cancelled, |_| {})
}

/// Estimates the most memory that [`decode`] uses at once. The `compare` example
/// prints it next to measured peaks.
pub fn working_bytes(probe: &Probe, max_pixel: u32) -> u64 {
    let pixels = u64::from(probe.width) * u64::from(probe.height);
    let longest = probe.width.max(probe.height).max(1);
    let side = max_pixel.clamp(1, longest);
    let square = |side: u32| u64::from(side) * u64::from(side);
    let result = pixels * square(side) / square(longest);
    let work = match probe.format {
        Format::Jpeg => {
            let by = jpeg::reduction(longest, side);
            // A progressive file keeps two bytes per coefficient of all scans.
            let coefficients = if probe.interlaced { 6 * pixels } else { 0 };
            coefficients + 4 * pixels / square(by) + 4 * result
        }
        Format::Png if probe.interlaced => 4 * (pixels + result),
        Format::Png => 8 * result,
    };
    const OVERHEAD: u64 = 2 << 20;
    probe.fingerprint.size + OVERHEAD + work
}

/// Points where a test can act on the file or cancel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Opened,
    Read,
    Decoded,
}

fn decode_observed(
    path: &Path,
    max_pixel: u32,
    cancelled: &AtomicBool,
    reached: impl FnMut(Stage),
) -> Result<Pixels, MediaError> {
    proceed(cancelled)?;
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    let result = decode_open(&mut file, fingerprint, max_pixel, cancelled, reached);
    if !matches!(result, Err(MediaError::Cancelled)) {
        // This also explains a failure to decode a file that is being written.
        unchanged(&file, fingerprint)?;
    }
    result
}

fn decode_open(
    file: &mut File,
    fingerprint: Fingerprint,
    max_pixel: u32,
    cancelled: &AtomicBool,
    mut reached: impl FnMut(Stage),
) -> Result<Pixels, MediaError> {
    let proceed = || proceed(cancelled);
    reached(Stage::Opened);
    let bytes = read(file, fingerprint.size, proceed)?;
    reached(Stage::Read);
    proceed()?;
    let header = Header::new(&bytes)?;
    let source = header.size();
    let result = fit(source, max_pixel);
    let mut rgba = match &header {
        Header::Jpeg(jpeg) if jpeg::is_complete(&bytes) => jpeg::decode(&bytes, jpeg, result)?,
        Header::Png(_) if png::is_complete(&bytes) => png::decode(&bytes, result, proceed)?,
        _ => return Err(MediaError::Corrupt),
    };
    drop(bytes);
    reached(Stage::Decoded);
    proceed()?;
    if let Some(profile) = header.profile() {
        color::to_srgb(&mut rgba, result.0 as usize, profile);
    }
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let image = RgbaImage::from_raw(result.0, result.1, rgba).ok_or(MediaError::Corrupt)?;
    // The image only moves pixels here, so it does not matter that they are BGRA.
    let mut image = DynamicImage::ImageRgba8(image);
    image.apply_orientation(header.orientation());
    Ok(Pixels {
        width: image.width(),
        height: image.height(),
        bgra: image.into_bytes(),
        fingerprint,
    })
}

/// The size with the longest side at most `max_pixel`.
fn fit((width, height): (u32, u32), max_pixel: u32) -> (u32, u32) {
    let longest = width.max(height);
    let side = max_pixel.clamp(1, longest);
    let scale = |length: u32| {
        let rounded =
            (u64::from(length) * u64::from(side) + u64::from(longest) / 2) / u64::from(longest);
        (rounded as u32).max(1)
    };
    (scale(width), scale(height))
}

fn oriented((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

enum Header {
    Jpeg(jpeg::Header),
    Png(png::Header),
}

impl Header {
    fn new(bytes: &[u8]) -> Result<Self, MediaError> {
        let header = match bytes {
            [] => return Err(MediaError::Corrupt),
            [0xff, 0xd8, ..] => Self::Jpeg(jpeg::header(bytes)?),
            _ if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => Self::Png(png::header(bytes)?),
            _ => return Err(MediaError::Unsupported),
        };
        let (width, height) = header.size();
        match u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
            true => Err(MediaError::TooLarge),
            false => Ok(header),
        }
    }

    fn format(&self) -> Format {
        match self {
            Self::Jpeg(_) => Format::Jpeg,
            Self::Png(_) => Format::Png,
        }
    }

    /// As stored, before orientation.
    fn size(&self) -> (u32, u32) {
        match self {
            Self::Jpeg(header) => (header.width, header.height),
            Self::Png(header) => (header.width, header.height),
        }
    }

    fn orientation(&self) -> Orientation {
        match self {
            Self::Jpeg(header) => header.orientation,
            Self::Png(header) => header.orientation,
        }
    }

    fn profile(&self) -> Option<&[u8]> {
        match self {
            Self::Jpeg(header) => header.profile.as_deref(),
            Self::Png(header) => header.profile.as_deref(),
        }
    }
}

fn proceed(cancelled: &AtomicBool) -> Result<(), MediaError> {
    match cancelled.load(Ordering::Relaxed) {
        true => Err(MediaError::Cancelled),
        false => Ok(()),
    }
}

fn read_header(file: &mut File, size: u64, cancelled: &AtomicBool) -> Result<Header, MediaError> {
    if size > MAX_ENCODED_BYTES {
        return Err(MediaError::TooLarge);
    }
    let start = read(file, size.min(HEADER_BYTES), || proceed(cancelled))?;
    let result = Header::new(&start);
    // A color profile or an embedded preview can push the size further back.
    if !matches!(result, Err(MediaError::Corrupt)) || size <= HEADER_BYTES {
        return result;
    }
    static TURN: Mutex<()> = Mutex::new(());
    let mut turn = None;
    while size > SHARED_BYTES && turn.is_none() {
        proceed(cancelled)?;
        turn = match TURN.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(guard)) => Some(guard.into_inner()),
            Err(TryLockError::WouldBlock) => {
                thread::sleep(Duration::from_millis(2));
                None
            }
        };
    }
    file.rewind().map_err(unavailable)?;
    Header::new(&read(file, size, || proceed(cancelled))?)
}

fn open(path: &Path) -> Result<(File, Fingerprint), MediaError> {
    let file = OpenOptions::new()
        .read(true)
        // Opening a FIFO would otherwise wait for its writer.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) => MediaError::Unsupported,
            _ => unavailable(error),
        })?;
    let fingerprint = stat(&file)?;
    Ok((file, fingerprint))
}

fn stat(file: &File) -> Result<Fingerprint, MediaError> {
    let metadata = file.metadata().map_err(unavailable)?;
    if !metadata.is_file() {
        return Err(MediaError::Unsupported);
    }
    let nanoseconds =
        |seconds: i64, rest: i64| i128::from(seconds) * 1_000_000_000 + i128::from(rest);
    Ok(Fingerprint {
        volume: metadata.dev(),
        file: metadata.ino(),
        size: metadata.size(),
        modified_ns: nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
        changed_ns: nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
    })
}

fn unchanged(file: &File, fingerprint: Fingerprint) -> Result<(), MediaError> {
    match stat(file)? == fingerprint {
        true => Ok(()),
        false => Err(MediaError::ChangedWhileReading),
    }
}

/// Reads up to `size` bytes, fewer when the file has become shorter.
fn read(
    file: &mut File,
    size: u64,
    proceed: impl Fn() -> Result<(), MediaError>,
) -> Result<Vec<u8>, MediaError> {
    if size > MAX_ENCODED_BYTES {
        return Err(MediaError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(size as usize);
    while (bytes.len() as u64) < size {
        proceed()?;
        let next = READ_BYTES.min(size - bytes.len() as u64);
        if file
            .take(next)
            .read_to_end(&mut bytes)
            .map_err(unavailable)?
            == 0
        {
            break;
        }
    }
    Ok(bytes)
}

fn unavailable(error: io::Error) -> MediaError {
    MediaError::Unavailable(error.kind())
}

#[cfg(test)]
mod tests;
