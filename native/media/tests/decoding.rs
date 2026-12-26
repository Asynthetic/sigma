//! Probing and decoding of generated files.
#![cfg(target_os = "macos")]

mod support;

use std::{
    ffi::CString,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::Path,
    sync::atomic::AtomicBool,
};

use objc2_core_graphics::kCGColorSpaceDisplayP3;
use support::{Directory, Source, encode};
use visual_manager_media::{
    Format, MAX_ENCODED_BYTES, MediaError, Pixels, Probe, decode, fingerprint, supported,
    working_bytes,
};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

// Encoded once with ImageIO, since not every machine that can decode these
// formats can encode them. Both show `corners(48, 32)`.
const HEIC: &[u8] = include_bytes!("fixtures/corners.heic");
const AVIF: &[u8] = include_bytes!("fixtures/corners.avif");

fn pixels(path: &Path, max_pixel: u32) -> Result<Pixels, MediaError> {
    decode(path, max_pixel, &AtomicBool::new(false))
}

fn probe(path: &Path) -> Result<Probe, MediaError> {
    visual_manager_media::probe(path, &AtomicBool::new(false))
}

/// The error of both calls, which have to agree.
fn error(path: &Path) -> MediaError {
    let error = pixels(path, 64).err().expect("decode should fail");
    assert_eq!(probe(path).err(), Some(error));
    error
}

/// A pixel as red, green, blue and alpha.
fn at(pixels: &Pixels, x: u32, y: u32) -> [u8; 4] {
    let start = ((y * pixels.width + x) * 4) as usize;
    let [b, g, r, a] = pixels.bgra[start..start + 4].try_into().unwrap();
    [r, g, b, a]
}

#[track_caller]
fn assert_close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
    assert!(
        (0..4).all(|channel| actual[channel].abs_diff(expected[channel]) <= tolerance),
        "{actual:?} is not within {tolerance} of {expected:?}"
    );
}

/// Checks the middle of each quadrant, in reading order.
#[track_caller]
fn assert_corners(pixels: &Pixels, expected: [[u8; 4]; 4]) {
    let (width, height) = (pixels.width, pixels.height);
    assert_eq!(pixels.bgra.len(), (width * height * 4) as usize);
    for (index, expected) in (0..).zip(expected) {
        let (x, y) = (index % 2 * 2 + 1, index / 2 * 2 + 1);
        assert_close(at(pixels, width * x / 4, height * y / 4), expected, 8);
    }
}

/// Quadrants of red, green, blue and white in reading order.
fn corners(width: u32, height: u32) -> Vec<u8> {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x < width / 2, y < height / 2)))
        .flat_map(|quadrant| match quadrant {
            (true, true) => [255, 0, 0, 255],
            (false, true) => [0, 255, 0, 255],
            (true, false) => [0, 0, 255, 255],
            (false, false) => [255, 255, 255, 255],
        })
        .collect()
}

fn webp(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(rgba, width, height, image::ExtendedColorType::Rgba8)
        .unwrap();
    bytes
}

/// The corners in every qualified format.
fn every_format() -> Vec<(Format, &'static str, Vec<u8>)> {
    let rgba = corners(48, 32);
    let encoded = |kind| encode(kind, &Source::opaque(48, 32, &rgba));
    vec![
        (Format::Jpeg, "a.jpg", encoded("public.jpeg")),
        (Format::Png, "a.png", encoded("public.png")),
        (Format::Tiff, "a.tiff", encoded("public.tiff")),
        (Format::Heic, "a.heic", HEIC.to_vec()),
        (Format::Avif, "a.avif", AVIF.to_vec()),
        (Format::Gif, "a.gif", encoded("com.compuserve.gif")),
        (Format::WebP, "a.webp", webp(48, 32, &rgba)),
        (Format::Bmp, "a.bmp", encoded("com.microsoft.bmp")),
    ]
}

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// A PNG whose header declares this size, while its data has 48 by 32 pixels.
fn png_declaring(width: u32, height: u32) -> Vec<u8> {
    let mut png = encode("public.png", &Source::opaque(48, 32, &corners(48, 32)));
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    let crc = crc(&png[12..29]).to_be_bytes();
    png[29..33].copy_from_slice(&crc);
    png
}

#[test]
fn every_qualified_format_probes_and_decodes_to_the_same_picture() {
    let directory = Directory::new();
    for (format, name, bytes) in every_format() {
        let path = directory.file(name, bytes);
        let probe = probe(&path).unwrap_or_else(|error| panic!("{format:?}: {error:?}"));
        assert_eq!((probe.format, probe.width, probe.height), (format, 48, 32));
        let pixels = pixels(&path, 48).unwrap_or_else(|error| panic!("{format:?}: {error:?}"));
        assert_eq!((pixels.width, pixels.height), (48, 32), "{format:?}");
        assert_eq!(pixels.fingerprint, probe.fingerprint);
        assert_eq!(fingerprint(&path), Ok(probe.fingerprint));
        assert_corners(&pixels, [RED, GREEN, BLUE, WHITE]);
    }
}

#[test]
fn threads_can_decode_at_the_same_time() {
    let directory = Directory::new();
    let paths: Vec<_> = every_format()
        .into_iter()
        .map(|(_, name, bytes)| directory.file(name, bytes))
        .collect();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for path in &paths {
                    assert_corners(&pixels(path, 24).unwrap(), [RED, GREEN, BLUE, WHITE]);
                }
            });
        }
    });
}

#[test]
fn contents_decide_the_format_when_the_extension_names_another() {
    let directory = Directory::new();
    let png = encode("public.png", &Source::opaque(48, 32, &corners(48, 32)));
    let path = directory.file("really-a-png.JPG", png);
    assert_eq!(probe(&path).unwrap().format, Format::Png);
    assert_corners(&pixels(&path, 48).unwrap(), [RED, GREEN, BLUE, WHITE]);
}

#[test]
fn every_exif_orientation_is_applied_to_size_and_pixels() {
    let directory = Directory::new();
    let rgba = corners(48, 32);
    let expected = [
        [RED, GREEN, BLUE, WHITE],
        [GREEN, RED, WHITE, BLUE],
        [WHITE, BLUE, GREEN, RED],
        [BLUE, WHITE, RED, GREEN],
        [RED, BLUE, GREEN, WHITE],
        [BLUE, RED, WHITE, GREEN],
        [WHITE, GREEN, BLUE, RED],
        [GREEN, WHITE, RED, BLUE],
    ];
    for (kind, extension) in [
        ("public.jpeg", "jpg"),
        ("public.tiff", "tif"),
        ("public.png", "png"),
    ] {
        for (orientation, expected) in (1..).zip(expected) {
            let source = Source {
                orientation: Some(orientation),
                ..Source::opaque(48, 32, &rgba)
            };
            let path = directory.file(&format!("{orientation}.{extension}"), encode(kind, &source));
            let size = if orientation < 5 { (48, 32) } else { (32, 48) };
            let probe = probe(&path).unwrap();
            assert_eq!((probe.width, probe.height), size, "{kind} {orientation}");
            for max_pixel in [48, 24] {
                let pixels = pixels(&path, max_pixel).unwrap();
                let scale = 48 / max_pixel;
                assert_eq!(
                    (pixels.width, pixels.height),
                    (size.0 / scale, size.1 / scale),
                    "{kind} {orientation}"
                );
                assert_corners(&pixels, expected);
            }
        }
    }
}

#[test]
fn an_orientation_stored_after_the_pixels_is_probed() {
    let directory = Directory::new();
    let mut random = 1_u32;
    let noise: Vec<u8> = std::iter::repeat_with(|| {
        random = random.wrapping_mul(0x915f_77f5).wrapping_add(1);
        [
            (random >> 24) as u8,
            (random >> 16) as u8,
            (random >> 8) as u8,
            255,
        ]
    })
    .take(400 * 300)
    .flatten()
    .collect();
    let image = webp(400, 300, &noise);
    // One EXIF entry, orientation 6.
    let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    // The extended header holds the EXIF flag and the size, less one.
    let mut bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x08\0\0\0".to_vec();
    bytes.extend([143, 1, 0, 43, 1, 0]);
    bytes.extend(&image[12..]);
    bytes.extend(b"EXIF\x1a\0\0\0");
    bytes.extend(exif);
    let size = bytes.len() as u32 - 8;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    assert!(size > 300_000, "longer than a probe first reads");

    let path = directory.file("a.webp", bytes);
    let probe = probe(&path).unwrap();
    assert_eq!((probe.width, probe.height), (300, 400));
    let pixels = pixels(&path, 200).unwrap();
    assert_eq!((pixels.width, pixels.height), (150, 200));
}

#[test]
fn the_longest_side_is_bounded_and_never_enlarged() {
    let directory = Directory::new();
    for (width, height) in [(300, 200), (200, 300), (300, 1), (1, 1)] {
        let rgba = corners(width, height);
        for (kind, extension) in [("public.jpeg", "jpg"), ("public.png", "png")] {
            let bytes = encode(kind, &Source::opaque(width, height, &rgba));
            let path = directory.file(&format!("{width}x{height}.{extension}"), bytes);
            let longest = width.max(height);
            for max_pixel in [0, 1, 7, 128, 299, 300, 301, u32::MAX] {
                let pixels = pixels(&path, max_pixel).unwrap();
                assert_eq!(
                    pixels.width.max(pixels.height),
                    longest.min(max_pixel.max(1)),
                    "{kind} {width}x{height} at {max_pixel}"
                );
                assert_eq!(
                    pixels.bgra.len(),
                    (pixels.width * pixels.height * 4) as usize
                );
            }
        }
    }
}

#[test]
fn transparent_colors_are_not_premultiplied() {
    let directory = Directory::new();
    // Premultiplied, as the encoder expects: red at half opacity.
    let half_red: Vec<u8> = [128, 0, 0, 128].repeat(16 * 16);
    let clear: Vec<u8> = [0; 4].repeat(16 * 16);
    for kind in ["public.png", "public.tiff"] {
        for (rgba, expected) in [(&half_red, [255, 0, 0, 128]), (&clear, [0; 4])] {
            let source = Source {
                alpha: true,
                ..Source::opaque(16, 16, rgba)
            };
            let path = directory.file("alpha.png", encode(kind, &source));
            assert!(probe(&path).unwrap().has_alpha, "{kind}");
            for max_pixel in [16, 8] {
                assert_eq!(at(&pixels(&path, max_pixel).unwrap(), 4, 4), expected);
            }
        }
    }
    let path = directory.file("alpha.webp", webp(16, 16, &[255, 0, 0, 128].repeat(256)));
    assert!(probe(&path).unwrap().has_alpha);
    assert_eq!(at(&pixels(&path, 16).unwrap(), 4, 4), [255, 0, 0, 128]);

    let opaque = encode("public.png", &Source::opaque(48, 32, &corners(48, 32)));
    let path = directory.file("opaque.png", opaque);
    assert!(!probe(&path).unwrap().has_alpha);
}

#[test]
fn display_p3_colors_are_converted_to_srgb() {
    let directory = Directory::new();
    let stored = [180, 100, 60, 255];
    let rgba = stored.repeat(16 * 16);
    let source = Source {
        // SAFETY: an immutable string exported by CoreGraphics.
        space: Some(unsafe { kCGColorSpaceDisplayP3 }),
        ..Source::opaque(16, 16, &rgba)
    };
    // The two spaces share a transfer curve and white point.
    let [r, g, b] = [stored[0], stored[1], stored[2]].map(|value| {
        let value = f64::from(value) / 255.;
        match value <= 0.04045 {
            true => value / 12.92,
            false => ((value + 0.055) / 1.055).powf(2.4),
        }
    });
    let encode_srgb = |value: f64| match value <= 0.0031308 {
        true => (value * 12.92 * 255.).round() as u8,
        false => ((1.055 * value.powf(1. / 2.4) - 0.055) * 255.).round() as u8,
    };
    let expected = [
        encode_srgb(1.2249 * r - 0.2249 * g),
        encode_srgb(-0.0421 * r + 1.0421 * g),
        encode_srgb(-0.0196 * r - 0.0786 * g + 1.0983 * b),
        255,
    ];
    assert!(expected[0].abs_diff(stored[0]) > 8, "a visible difference");
    for (kind, name) in [("public.png", "p3.png"), ("public.jpeg", "p3.jpg")] {
        let path = directory.file(name, encode(kind, &source));
        assert_close(at(&pixels(&path, 16).unwrap(), 8, 8), expected, 2);
    }
}

#[test]
fn untagged_color_is_taken_as_srgb() {
    let directory = Directory::new();
    let path = directory.path("untagged.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([180, 100, 60]))
        .save(&path)
        .unwrap();
    assert_close(
        at(&pixels(&path, 16).unwrap(), 8, 8),
        [180, 100, 60, 255],
        1,
    );
}

#[test]
fn a_file_cut_short_is_corrupt_in_every_format() {
    let directory = Directory::new();
    for (format, name, bytes) in every_format() {
        // A few trailing bytes may be metadata or an end marker without which
        // the picture is whole, so at least a tenth goes missing.
        let step = bytes.len().div_ceil(500);
        for kept in (0..bytes.len() * 9 / 10).step_by(step) {
            let path = directory.file(name, &bytes[..kept]);
            let result = pixels(&path, 48).map(|pixels| pixels.width);
            assert!(
                matches!(result, Err(MediaError::Corrupt | MediaError::Unsupported)),
                "{format:?} cut to {kept} bytes: {result:?}"
            );
        }
    }
}

#[test]
fn an_interlaced_png_counts_as_decoded_whole() {
    let directory = Directory::new();
    let mut png = encode("public.png", &Source::opaque(400, 300, &corners(400, 300)));
    let plain = probe(&directory.file("a.png", &png)).unwrap();
    png[28] = 1;
    let checksum = crc(&png[12..29]).to_be_bytes();
    png[29..33].copy_from_slice(&checksum);
    let interlaced = probe(&directory.file("b.png", &png)).unwrap();
    assert!(!plain.interlaced && interlaced.interlaced);
    let more = working_bytes(&interlaced, 64) - working_bytes(&plain, 64);
    assert!(more > 400 * 300 * 6, "{more}");
}

#[test]
fn a_cancelled_probe_stops() {
    let directory = Directory::new();
    let path = directory.file("a.jpg", [0; 64]);
    let result = visual_manager_media::probe(&path, &AtomicBool::new(true));
    assert_eq!(result.err(), Some(MediaError::Cancelled));
}

#[test]
fn data_after_the_end_of_a_jpeg_is_ignored() {
    let directory = Directory::new();
    let jpeg = encode("public.jpeg", &Source::opaque(48, 32, &corners(48, 32)));
    let path = directory.file("a.jpg", [&jpeg[..], b"appended by a camera"].concat());
    assert_corners(&pixels(&path, 48).unwrap(), [RED, GREEN, BLUE, WHITE]);

    let unfinished = [&jpeg[..jpeg.len() / 2], &[0; 4096]].concat();
    let path = directory.file("b.jpg", unfinished);
    assert_eq!(pixels(&path, 48).err(), Some(MediaError::Corrupt));
}

#[test]
fn a_header_beyond_the_first_read_is_still_found() {
    let directory = Directory::new();
    let jpeg = encode("public.jpeg", &Source::opaque(48, 32, &corners(48, 32)));
    let comment = [&[0xff, 0xfe, 0xff, 0xff][..], &[b' '; 65533]].concat();
    let bytes = [&jpeg[..2], &comment.repeat(5), &jpeg[2..]].concat();
    let path = directory.file("late.jpg", bytes);
    let probe = probe(&path).unwrap();
    assert_eq!((probe.width, probe.height), (48, 32));
}

#[test]
fn malformed_contents_return_errors() {
    let directory = Directory::new();
    let empty = directory.file("empty.jpg", []);
    assert_eq!(error(&empty), MediaError::Corrupt);
    let text = directory.file("text.jpg", "not an image at all, only words".repeat(20));
    assert_eq!(error(&text), MediaError::Unsupported);
    let header = directory.file("header.png", &png_declaring(48, 32)[..33]);
    assert_eq!(pixels(&header, 64).err(), Some(MediaError::Corrupt));
    let pdf = directory.file("document.png", b"%PDF-1.4\n%%EOF\n");
    assert_eq!(error(&pdf), MediaError::Unsupported);
}

#[test]
fn altered_bytes_never_panic() {
    let directory = Directory::new();
    let mut random = 1_u32;
    for (_, name, bytes) in every_format() {
        for _ in 0..40 {
            let mut bytes = bytes.clone();
            for _ in 0..4 {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let at = random as usize % bytes.len();
                bytes[at] = (random >> 24) as u8;
            }
            let path = directory.file(name, bytes);
            let _ = probe(&path);
            if let Ok(pixels) = pixels(&path, 32) {
                assert!(pixels.width <= 32 && pixels.height <= 32);
            }
        }
    }
}

#[test]
fn declared_sizes_are_checked_before_decoding() {
    let directory = Directory::new();
    let path = directory.file("zero.png", png_declaring(0, 32));
    assert_eq!(error(&path), MediaError::Corrupt);

    // ImageIO itself refuses a size the data cannot possibly fill.
    let path = directory.file("implausible.png", png_declaring(60_000, 60_000));
    assert_eq!(error(&path), MediaError::Corrupt);
    let mut jpeg = encode("public.jpeg", &Source::opaque(48, 32, &corners(48, 32)));
    let frame = jpeg.windows(2).position(|marker| marker == [0xff, 0xc0]);
    let size = frame.unwrap() + 5;
    jpeg[size..size + 4].copy_from_slice(&[0xff, 0xdc, 0xff, 0xdc]);
    let path = directory.file("implausible.jpg", jpeg);
    assert_eq!(error(&path), MediaError::Corrupt);

    // 160 megapixels of one bit each, all present, in a sparse file.
    let (width, height, data) = (20_000_u32, 8_000_u32, 20_000_000_u32);
    let mut bitmap = b"BM".to_vec();
    for field in [
        data + 62,
        0,
        62,
        40,
        width,
        height,
        1 << 16 | 1,
        0,
        data,
        0,
        0,
        2,
        2,
    ] {
        bitmap.extend(field.to_le_bytes());
    }
    let path = directory.file("large.bmp", bitmap);
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_len(u64::from(data) + 62).unwrap();
    assert_eq!(error(&path), MediaError::TooLarge);
}

#[test]
fn a_file_over_the_encoded_limit_is_not_read() {
    let directory = Directory::new();
    let path = directory.file("sparse.tif", []);
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_len(MAX_ENCODED_BYTES + 1).unwrap();
    assert_eq!(error(&path), MediaError::TooLarge);
}

#[test]
fn only_regular_files_are_opened() {
    let directory = Directory::new();
    let folder = directory.path("folder.png");
    fs::create_dir(&folder).unwrap();
    let target = directory.file(
        "target.png",
        encode("public.png", &Source::opaque(48, 32, &corners(48, 32))),
    );
    let link = directory.path("link.png");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let fifo = directory.path("fifo.png");
    let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a terminated string.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for path in [&folder, &link, &fifo] {
        assert_eq!(error(path), MediaError::Unsupported, "{path:?}");
        assert_eq!(fingerprint(path), Err(MediaError::Unsupported));
    }
}

#[test]
fn missing_and_unreadable_files_are_unavailable() {
    let directory = Directory::new();
    let path = directory.file("gone.png", png_declaring(48, 32));
    assert!(pixels(&path, 48).is_ok());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // SAFETY: always succeeds. Permissions do not apply to root.
    if unsafe { libc::geteuid() } != 0 {
        let denied = MediaError::Unavailable(io::ErrorKind::PermissionDenied);
        assert_eq!(error(&path), denied);
    }
    fs::remove_file(&path).unwrap();
    let missing = MediaError::Unavailable(io::ErrorKind::NotFound);
    assert_eq!(error(&path), missing);
    assert_eq!(fingerprint(&path), Err(missing));
}

#[test]
fn a_cancelled_decode_does_not_open_the_file() {
    let missing = Path::new("/nonexistent/a.png");
    assert_eq!(
        decode(missing, 64, &AtomicBool::new(true)).err(),
        Some(MediaError::Cancelled)
    );
}

#[test]
fn extensions_select_supported_files_without_reading_them() {
    for name in [
        "a.jpg", "a.JPEG", "b.c.png", "a.tif", "a.HEIC", "a.webp", "a.ARW", "a.dng",
    ] {
        assert!(supported(Path::new(name)), "{name}");
    }
    let directory = Directory::new();
    let png = encode("public.png", &Source::opaque(48, 32, &corners(48, 32)));
    for name in [
        "png", ".png", "a.txt", "a.mp4", "a.svg", "a.cr2", "a.nef", "a.raf",
    ] {
        assert!(!supported(Path::new(name)), "{name}");
        assert_eq!(error(&directory.file(name, &png)), MediaError::Unsupported);
    }
}

#[test]
fn a_rewrite_changes_the_fingerprint_and_reading_does_not() {
    let directory = Directory::new();
    let path = directory.file("a.png", png_declaring(48, 32));
    let before = fingerprint(&path).unwrap();
    pixels(&path, 48).unwrap();
    assert_eq!(fingerprint(&path), Ok(before));
    fs::rename(directory.file("b.png", png_declaring(48, 32)), &path).unwrap();
    assert_ne!(fingerprint(&path), Ok(before));
}
