//! Probes and decodes still images with Apple's ImageIO and CoreGraphics.
//!
//! Every function blocks and may be called from any thread. Nothing is cached or
//! scheduled here, so concurrency and memory use are the
//! caller's to bound. One [`decode`] holds the bytes it read, up to
//! [`MAX_ENCODED_BYTES`], ImageIO's working memory, and twice the size of the
//! returned pixels while it converts them.
//!
//! The file is read from one descriptor into memory before ImageIO sees it.
//! ImageIO reads a whole callback-based data provider in one request anyway,
//! and touching a memory map raises `SIGBUS` when another process truncates the
//! file or its volume disappears.
//!
//! A small preview of a HEIC file comes from its embedded thumbnail, if that
//! belongs to the image. RAW files are shown by the JPEG preview that the camera
//! or converter stored in them. In both cases only that part of the file is read.
//! RAW images are never developed, so the embedded preview is as sharp as they
//! get.
#![cfg(target_os = "macos")]

mod companion;
mod container;
mod details;
mod heif;
mod imageio;
mod movie;
mod raw;
mod tiff;

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{
        Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use objc2::rc::autoreleasepool;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;

pub use companion::{Evidence, Pairing, evidence};
pub use details::details;
use imageio::{Drawing, Header, Source};
use raw::Raw;
pub use visual_manager_core::{
    details::{Details, Origin, Shot, Video},
    identity::Fingerprint,
};

/// Largest file that is read, which holds a 16-bit RGB TIFF of 44 megapixels.
pub const MAX_ENCODED_BYTES: u64 = 256 * 1024 * 1024;
/// Most pixels an image may declare, enough for a 102 megapixel camera. The
/// working memory of some encodings, GIF for one, grows with this size rather
/// than with the size requested.
pub const MAX_SOURCE_PIXELS: u64 = 128 * 1024 * 1024;
/// What is read first. It is enough for [`probe`] in most files, and holds the
/// embedded thumbnail of every HEIC photo that was examined.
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
    Tiff,
    Heic,
    Avif,
    Gif,
    WebP,
    Bmp,
    /// ARW or DNG, of which only an embedded preview is shown.
    Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Size after orientation, as [`decode`] presents it at most. For a RAW file
    /// this is its largest embedded preview, not the size of the sensor.
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// The encoding has an alpha channel, which may still be opaque throughout.
    pub has_alpha: bool,
    /// A PNG that has to be decoded at full size.
    pub interlaced: bool,
    pub embedded: Option<Embedded>,
    pub fingerprint: Fingerprint,
}

/// A picture inside the file that [`decode`] uses for every `max_pixel` up to
/// its own longest side, without reading the rest of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Embedded {
    pub side: u32,
    /// What has to be read for it.
    pub bytes: u64,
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
    /// Not a regular file, not in a supported [`Format`], or a RAW file without
    /// a usable embedded preview. Links are not followed.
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
    const EXTENSIONS: [&str; 11] = [
        "jpg", "jpeg", "png", "tif", "tiff", "heic", "heif", "avif", "gif", "webp", "bmp",
    ];
    has_extension(path, &EXTENSIONS) || is_raw(path)
}

/// Whether the file is named like a RAW file. Its contents look like any TIFF.
pub fn is_raw(path: &Path) -> bool {
    has_extension(path, &["arw", "dng"])
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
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
/// until [`decode`]. In a RAW file, truncation behind the preview always does. Large files that have to be read whole take turns, because
/// nobody can tell how much memory a probe needs before it has run.
///
/// `cancelled` is checked between reads and while waiting for a turn.
pub fn probe(path: &Path, cancelled: &AtomicBool) -> Result<Probe, MediaError> {
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    let size = fingerprint.size;
    let result = proceed(cancelled).and_then(|()| match previews(path, &file, size)? {
        Some(raw) => Ok(raw_probe(&raw, fingerprint)),
        None => autoreleasepool(|_| {
            let (header, embedded) = header(&mut file, size, cancelled)?;
            Ok(Probe {
                width: header.width,
                height: header.height,
                format: header.format,
                has_alpha: header.has_alpha,
                interlaced: header.interlaced,
                embedded,
                fingerprint,
            })
        }),
    });
    if !matches!(result, Err(MediaError::Cancelled)) {
        unchanged(&file, fingerprint)?;
    }
    result
}

fn raw_probe(raw: &Raw, fingerprint: Fingerprint) -> Probe {
    let largest = raw.largest();
    let (width, height) = raw.shown();
    Probe {
        width,
        height,
        format: Format::Raw,
        has_alpha: false,
        interlaced: false,
        embedded: Some(Embedded {
            side: largest.side(),
            bytes: raw.read as u64 + largest.length,
        }),
        fingerprint,
    }
}

/// Decodes the first or primary image, oriented for display and converted to
/// sRGB, with its longest side at most `max_pixel`. It is never enlarged, and a
/// `max_pixel` of zero counts as one.
///
/// A HEIC thumbnail stands in for the image where it is large enough, so a
/// larger `max_pixel` can show finer detail of the same picture. The largest
/// preview of a RAW file is all there is: asking for more returns it as it is.
///
/// `cancelled` is checked before opening, between reads, before decoding and
/// before the color conversion. A system call or ImageIO decode in progress
/// cannot be interrupted; its result is discarded afterwards.
pub fn decode(path: &Path, max_pixel: u32, cancelled: &AtomicBool) -> Result<Pixels, MediaError> {
    decode_observed(path, max_pixel, cancelled, |_| {})
}

/// Estimates the most memory that [`decode`] uses at once. The `compare` example
/// prints it next to measured peaks, which it exceeds or comes within 10% of.
///
/// An embedded picture counts by its own size, whatever the size of the file.
///
/// ImageIO shrinks a JPEG by up to eight while it decodes, and works through
/// HEIC, TIFF and PNG in parts, except for interlaced PNG. The other formats are
/// assumed to be decoded at full size.
pub fn working_bytes(probe: &Probe, max_pixel: u32) -> u64 {
    let pixels = u64::from(probe.width) * u64::from(probe.height);
    let longest = u64::from(probe.width.max(probe.height).max(1));
    let side = u64::from(max_pixel).clamp(1, longest);
    let result = pixels * side * side / (longest * longest);
    let whole = 8 * (pixels + result);
    let embedded = probe
        .embedded
        .filter(|embedded| side <= embedded.side.into());
    let encoded = embedded.map_or(probe.fingerprint.size, |embedded| embedded.bytes);
    let work = match probe.format {
        Format::Heic if let Some(embedded) = embedded => {
            const DECODER: u64 = 4 << 20;
            let side = u64::from(embedded.side);
            DECODER + 8 * (pixels * side * side / (longest * longest) + result)
        }
        Format::Jpeg | Format::Raw => {
            let shrunk = [8, 4, 2].into_iter().find(|by| longest / by >= side);
            let by = shrunk.unwrap_or(1);
            8 * (pixels / (by * by) + result)
        }
        Format::Png if probe.interlaced => whole,
        Format::Png | Format::Heic | Format::Tiff => (pixels + 24 * result).min(whole),
        Format::Avif | Format::Gif | Format::WebP | Format::Bmp => whole,
    };
    const OVERHEAD: u64 = 2 << 20;
    encoded + OVERHEAD + work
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
    mut reached: impl FnMut(Stage),
) -> Result<Pixels, MediaError> {
    let proceed = || proceed(cancelled);
    proceed()?;
    if !supported(path) {
        return Err(MediaError::Unsupported);
    }
    let (mut file, fingerprint) = open(path)?;
    reached(Stage::Opened);
    // ImageIO autoreleases objects, which a thread without a pool would leak.
    let size = fingerprint.size;
    let result = autoreleasepool(|_| {
        let (image, drawing) = match previews(path, &file, size)? {
            Some(raw) => {
                let mut result = Err(MediaError::Unsupported);
                for preview in raw.covering(max_pixel) {
                    file.seek(SeekFrom::Start(preview.offset))
                        .map_err(unavailable)?;
                    let bytes = read(&mut file, preview.length, proceed)?;
                    reached(Stage::Read);
                    proceed()?;
                    let has_profile = || bytes.windows(12).any(|name| name == b"ICC_PROFILE\0");
                    let drawing = Drawing {
                        orientation: raw.orientation,
                        adobe_rgb: preview.adobe_rgb && !has_profile(),
                    };
                    result = whole_picture(bytes, max_pixel, false).map(|image| (image, drawing));
                    // The next larger one may be intact.
                    if result.as_ref().err() != Some(&MediaError::Corrupt) {
                        break;
                    }
                }
                result?
            }
            None => {
                if size > MAX_ENCODED_BYTES {
                    return Err(MediaError::TooLarge);
                }
                let start = read(&mut file, size.min(HEADER_BYTES), proceed)?;
                let image = match embedded_picture(&file, &start, size, max_pixel)? {
                    Some(image) => image,
                    None => {
                        let bytes = read_on(&mut file, start, size, proceed)?;
                        reached(Stage::Read);
                        proceed()?;
                        whole_picture(bytes, max_pixel, true)?
                    }
                };
                (image, Drawing::PLAIN)
            }
        };
        reached(Stage::Decoded);
        proceed()?;
        let (width, height, bgra) = imageio::straight_srgb(&image, drawing)?;
        Ok(Pixels {
            width,
            height,
            bgra,
            fingerprint,
        })
    });
    if result != Err(MediaError::Cancelled) {
        // This also explains a failure to decode a file that is being written.
        unchanged(&file, fingerprint)?;
    }
    result
}

/// Decodes the primary image of a whole file, or of a preview taken out of one.
fn whole_picture(
    bytes: Vec<u8>,
    max_pixel: u32,
    oriented: bool,
) -> Result<CFRetained<CGImage>, MediaError> {
    let source = Source::new(bytes)?;
    let header = source.header()?;
    if !container::is_complete(header.format, source.bytes()) {
        return Err(MediaError::Corrupt);
    }
    let longest = header.width.max(header.height);
    source.picture(max_pixel.clamp(1, longest), oriented)
}

/// Decodes the thumbnail of a HEIC file that begins with `start`. Returns nothing
/// if the image itself has to be decoded.
fn embedded_picture(
    file: &File,
    start: &[u8],
    size: u64,
    max_pixel: u32,
) -> Result<Option<CFRetained<CGImage>>, MediaError> {
    let Some(thumbnail) = heif::thumbnail(start, size).filter(|found| found.side >= max_pixel)
    else {
        return Ok(None);
    };
    let (from, length) = (thumbnail.start, thumbnail.length as usize);
    let image = thumbnail.image;
    let single = match start.get(from as usize..from as usize + length) {
        Some(data) => thumbnail.into_file(data),
        None => {
            let mut data = vec![0; length];
            file.read_exact_at(&mut data, from).map_err(unavailable)?;
            thumbnail.into_file(&data)
        }
    };
    let picture = Source::new(single)?.picture(max_pixel.max(1), true).ok();
    // The size it was said to have might be wrong.
    Ok(picture.filter(|picture| {
        let side = |pixels| u32::try_from(pixels).unwrap_or(u32::MAX);
        let width = side(CGImage::width(Some(picture)));
        let height = side(CGImage::height(Some(picture)));
        // It may have been turned.
        let shapes = [(width, height), (height, width)];
        width.max(height) == max_pixel.max(1)
            && shapes.iter().any(|&shape| same_shape(shape, image))
    }))
}

/// Whether two sizes have the same proportions to within a hundredth, or a pixel
/// where that is more. Encoders round the sides of previews.
fn same_shape(a: (u32, u32), b: (u32, u32)) -> bool {
    let (a, b) = (
        (f64::from(a.0), f64::from(a.1)),
        (f64::from(b.0), f64::from(b.1)),
    );
    let scale = a.0.max(a.1) / b.0.max(b.1);
    let allowed = (a.0.max(a.1) / 100.).max(1.);
    (a.0 - b.0 * scale).abs() <= allowed && (a.1 - b.1 * scale).abs() <= allowed
}

/// The previews of a RAW file. A file that is only named like one is read by its
/// contents instead.
fn previews(path: &Path, file: &File, size: u64) -> Result<Option<Raw>, MediaError> {
    match is_raw(path) {
        true => raw::locate(file, size),
        false => Ok(None),
    }
}

fn proceed(cancelled: &AtomicBool) -> Result<(), MediaError> {
    match cancelled.load(Ordering::Relaxed) {
        true => Err(MediaError::Cancelled),
        false => Ok(()),
    }
}

fn header(
    file: &mut File,
    size: u64,
    cancelled: &AtomicBool,
) -> Result<(Header, Option<Embedded>), MediaError> {
    if size > MAX_ENCODED_BYTES {
        return Err(MediaError::TooLarge);
    }
    let start = read(file, size.min(HEADER_BYTES), || proceed(cancelled))?;
    let read_first = start.len() as u64;
    let thumbnail = heif::thumbnail(&start, size).map(|thumbnail| Embedded {
        side: thumbnail.side,
        bytes: match thumbnail.start + thumbnail.length <= read_first {
            true => read_first,
            false => read_first + thumbnail.length,
        },
    });
    let with_thumbnail = |header: Header| {
        let embedded = thumbnail.filter(|_| header.format == Format::Heic);
        (header, embedded)
    };
    let result = Source::new(start).and_then(|source| source.header());
    let needs_rest = match &result {
        // WebP stores its orientation after the pixels.
        Ok(header) => header.format == Format::WebP,
        // The size may be recorded further on, or at the end of a TIFF.
        Err(error) => *error == MediaError::Corrupt,
    };
    if !needs_rest || size <= HEADER_BYTES {
        return result.map(with_thumbnail);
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
    let source = Source::new(read(file, size, || proceed(cancelled))?)?;
    source.header().map(with_thumbnail)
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
    read_on(file, Vec::new(), size, proceed)
}

/// Reads on until there are up to `size` bytes in total.
fn read_on(
    file: &mut File,
    mut bytes: Vec<u8>,
    size: u64,
    proceed: impl Fn() -> Result<(), MediaError>,
) -> Result<Vec<u8>, MediaError> {
    if size > MAX_ENCODED_BYTES {
        return Err(MediaError::TooLarge);
    }
    bytes.reserve_exact((size as usize).saturating_sub(bytes.len()));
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
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, sync::atomic::AtomicUsize};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vm-media-unit-{}-{}.png",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            image::RgbImage::new(64, 32).save(&path).unwrap();
            Self(path)
        }

        fn decode(&self, reached: impl FnMut(Stage)) -> Result<Pixels, MediaError> {
            decode_observed(&self.0, 64, &AtomicBool::new(false), reached)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    const STAGES: [Stage; 3] = [Stage::Opened, Stage::Read, Stage::Decoded];

    #[test]
    fn a_file_rewritten_at_any_stage_is_reported_as_changed() {
        for stage in STAGES {
            let fixture = Fixture::new();
            let rewrite = |reached| {
                if reached == stage {
                    let mut bytes = fs::read(&fixture.0).unwrap();
                    bytes.push(0);
                    fs::write(&fixture.0, bytes).unwrap();
                }
            };
            assert_eq!(
                fixture.decode(rewrite).err(),
                Some(MediaError::ChangedWhileReading),
                "{stage:?}"
            );
            assert!(fixture.decode(|_| {}).is_ok(), "{stage:?}");
        }
    }

    #[test]
    fn a_file_truncated_before_it_is_read_is_changed_rather_than_corrupt() {
        let fixture = Fixture::new();
        let truncate = |reached| {
            if reached == Stage::Opened {
                fs::write(&fixture.0, []).unwrap();
            }
        };
        assert_eq!(
            fixture.decode(truncate).err(),
            Some(MediaError::ChangedWhileReading)
        );
    }

    #[test]
    fn a_file_replaced_by_rename_or_deleted_is_reported_as_changed() {
        for replace in [true, false] {
            let fixture = Fixture::new();
            let other = Fixture::new();
            let act = |reached| {
                if reached == Stage::Read {
                    match replace {
                        true => fs::rename(&other.0, &fixture.0).unwrap(),
                        false => fs::remove_file(&fixture.0).unwrap(),
                    }
                }
            };
            assert_eq!(
                fixture.decode(act).err(),
                Some(MediaError::ChangedWhileReading)
            );
        }
    }

    #[test]
    fn working_memory_follows_the_measured_peaks() {
        let probe = |format, size| Probe {
            width: 4000,
            height: 3000,
            format,
            has_alpha: false,
            interlaced: false,
            embedded: None,
            fingerprint: Fingerprint {
                volume: 0,
                file: 0,
                size,
                modified_ns: 0,
                changed_ns: 0,
            },
        };
        // Format, encoded size, longest side, measured peak, all in MB.
        for (format, size, side, measured) in [
            (Format::Jpeg, 4_500_000, 256, 8.),
            (Format::Jpeg, 4_500_000, 2048, 117.),
            (Format::Png, 16_100_000, 512, 28.),
            (Format::Png, 16_100_000, 2048, 88.),
            (Format::Heic, 5_400_000, 2048, 63.),
            (Format::Tiff, 36_000_000, 2048, 119.),
        ] {
            let estimate = working_bytes(&probe(format, size), side) as f64 / 1e6;
            assert!(
                estimate > measured * 0.8 && estimate < measured * 1.7,
                "{format:?} at {side}: {estimate}"
            );
        }
        // Size, side and bytes of the embedded picture, longest side requested,
        // and the median of the measured peaks.
        for (format, width, height, embedded, side, measured) in [
            (Format::Heic, 5712, 4284, (416, 262_144), 64, 5.7),
            (Format::Heic, 5712, 4284, (416, 262_144), 256, 6.0),
            (Format::Raw, 1616, 1080, (1616, 700_000), 64, 2.1),
            (Format::Raw, 1616, 1080, (1616, 700_000), 512, 5.8),
            (Format::Raw, 1616, 1080, (1616, 700_000), 4096, 26.0),
            (Format::Raw, 1024, 684, (1024, 130_000), 512, 3.7),
            (Format::Raw, 1024, 684, (1024, 130_000), 4096, 10.1),
        ] {
            let probe = Probe {
                width,
                height,
                embedded: Some(Embedded {
                    side: embedded.0,
                    bytes: embedded.1,
                }),
                ..probe(format, 25_000_000)
            };
            let estimate = working_bytes(&probe, side) as f64 / 1e6;
            assert!(
                estimate > measured && estimate < measured * 1.7,
                "{format:?} at {side}: {estimate}"
            );
        }
    }

    #[test]
    fn cancelling_stops_at_the_next_stage() {
        for (index, stage) in STAGES.into_iter().enumerate() {
            let fixture = Fixture::new();
            let cancelled = AtomicBool::new(false);
            let mut reached = Vec::new();
            let result = decode_observed(&fixture.0, 64, &cancelled, |at| {
                reached.push(at);
                cancelled.store(at == stage, Ordering::Relaxed);
            });
            assert_eq!(result.err(), Some(MediaError::Cancelled));
            assert_eq!(reached, STAGES[..=index]);
        }
    }
}
