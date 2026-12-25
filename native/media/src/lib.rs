//! Probes and decodes still images with Apple's ImageIO and CoreGraphics.
//!
//! Every function blocks and may be called from any thread. Nothing is cached or
//! scheduled here, so concurrency and memory use are the
//! caller's to bound. One [`decode`] holds the encoded file, up to
//! [`MAX_ENCODED_BYTES`], ImageIO's working memory, and twice the size of the
//! returned pixels while it converts them.
//!
//! The file is read from one descriptor into memory before ImageIO sees it.
//! ImageIO reads a whole callback-based data provider in one request anyway,
//! and touching a memory map raises `SIGBUS` when another process truncates the
//! file or its volume disappears.
//!
//! RAW files are not [`supported`]. ImageIO recognises many of them, but neither
//! their decoding nor their embedded previews have been qualified here.
#![cfg(target_os = "macos")]

mod container;
mod imageio;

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

use objc2::rc::autoreleasepool;

use imageio::{Header, Source};
pub use visual_manager_core::identity::Fingerprint;

/// Largest file that is read, which holds a 16-bit RGB TIFF of 44 megapixels.
pub const MAX_ENCODED_BYTES: u64 = 256 * 1024 * 1024;
/// Most pixels an image may declare, enough for a 102 megapixel camera. The
/// working memory of some encodings, GIF for one, grows with this size rather
/// than with the size requested.
pub const MAX_SOURCE_PIXELS: u64 = 128 * 1024 * 1024;
/// What [`probe`] reads before it falls back to the whole file.
const HEADER_BYTES: u64 = 256 * 1024;
/// Larger files are read whole by one [`probe`] at a time.
const SHARED_BYTES: u64 = 16 * 1024 * 1024;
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Size after orientation, as [`decode`] presents it.
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// The encoding has an alpha channel, which may still be opaque throughout.
    pub has_alpha: bool,
    /// A PNG that has to be decoded at full size.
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
    const EXTENSIONS: [&str; 11] = [
        "jpg", "jpeg", "png", "tif", "tiff", "heic", "heif", "avif", "gif", "webp", "bmp",
    ];
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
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
    let header = autoreleasepool(|_| header(&mut file, fingerprint.size, cancelled));
    if !matches!(header, Err(MediaError::Cancelled)) {
        unchanged(&file, fingerprint)?;
    }
    header.map(|header| Probe {
        width: header.width,
        height: header.height,
        format: header.format,
        has_alpha: header.has_alpha,
        interlaced: header.interlaced,
        fingerprint,
    })
}

/// Decodes the first or primary image, oriented for display and converted to
/// sRGB, with its longest side at most `max_pixel`. It is never enlarged, and a
/// `max_pixel` of zero counts as one.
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
/// ImageIO shrinks a JPEG by up to eight while it decodes, and works through
/// HEIC, TIFF and PNG in parts, except for interlaced PNG. The other formats are
/// assumed to be decoded at full size.
pub fn working_bytes(probe: &Probe, max_pixel: u32) -> u64 {
    let pixels = u64::from(probe.width) * u64::from(probe.height);
    let longest = u64::from(probe.width.max(probe.height).max(1));
    let side = u64::from(max_pixel).clamp(1, longest);
    let result = pixels * side * side / (longest * longest);
    let whole = 8 * (pixels + result);
    let work = match probe.format {
        Format::Jpeg => {
            let shrunk = [8, 4, 2].into_iter().find(|by| longest / by >= side);
            let by = shrunk.unwrap_or(1);
            8 * (pixels / (by * by) + result)
        }
        Format::Png if probe.interlaced => whole,
        Format::Png | Format::Heic | Format::Tiff => (pixels + 24 * result).min(whole),
        Format::Avif | Format::Gif | Format::WebP | Format::Bmp => whole,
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
    let result = autoreleasepool(|_| {
        let bytes = read(&mut file, fingerprint.size, proceed)?;
        reached(Stage::Read);
        proceed()?;
        let source = Source::new(bytes)?;
        let header = source.header()?;
        if !container::is_complete(header.format, source.bytes()) {
            return Err(MediaError::Corrupt);
        }
        let image = source.thumbnail(max_pixel.clamp(1, header.width.max(header.height)))?;
        reached(Stage::Decoded);
        proceed()?;
        let (width, height, bgra) = imageio::straight_srgb(&image)?;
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

fn proceed(cancelled: &AtomicBool) -> Result<(), MediaError> {
    match cancelled.load(Ordering::Relaxed) {
        true => Err(MediaError::Cancelled),
        false => Ok(()),
    }
}

fn header(file: &mut File, size: u64, cancelled: &AtomicBool) -> Result<Header, MediaError> {
    if size > MAX_ENCODED_BYTES {
        return Err(MediaError::TooLarge);
    }
    let start = read(file, size.min(HEADER_BYTES), || proceed(cancelled))?;
    let result = Source::new(start).and_then(|source| source.header());
    let needs_rest = match &result {
        // WebP stores its orientation after the pixels.
        Ok(header) => header.format == Format::WebP,
        // The size may be recorded further on, or at the end of a TIFF.
        Err(error) => *error == MediaError::Corrupt,
    };
    if !needs_rest || size <= HEADER_BYTES {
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
    Source::new(read(file, size, || proceed(cancelled))?)?.header()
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
