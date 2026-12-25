//! Embedded thumbnails of HEIC files and previews of RAW files.
#![cfg(target_os = "macos")]

mod support;

use std::{
    fs, ops::Range, os::unix::fs::FileExt, path::Path, sync::atomic::AtomicBool, time::Duration,
};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFMutableData, CFString, CFType};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImageAlphaInfo,
    kCGColorSpaceDisplayP3, kCGColorSpaceSRGB,
};
use objc2_image_io::{CGImageDestination, kCGImageDestinationEmbedThumbnail};
use support::{
    Directory, Source, encode,
    raw::{LONG, SHORT, Tiff, arw, dng},
};
use visual_manager_core::{
    identity::{Catalog, Locator, Observation, Reconciled},
    previews::{self, Demand, Limits, Outcome, Previews, TIERS, Work},
};
use visual_manager_media::{Embedded, Format, MediaError, Pixels, Probe, working_bytes};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
/// The corners of an image by its orientation, in reading order.
const TURNED: [[[u8; 4]; 4]; 8] = [
    [RED, GREEN, BLUE, WHITE],
    [GREEN, RED, WHITE, BLUE],
    [WHITE, BLUE, GREEN, RED],
    [BLUE, WHITE, RED, GREEN],
    [RED, BLUE, GREEN, WHITE],
    [BLUE, RED, WHITE, GREEN],
    [WHITE, GREEN, BLUE, RED],
    [GREEN, WHITE, RED, BLUE],
];

/// 1600 by 1200 in Display P3 with orientation 6 and a thumbnail of 320 by 240,
/// encoded once with ImageIO.
const HEIC: &[u8] = include_bytes!("fixtures/thumbnail.heic");
/// Where the thumbnail is, counted from the contents of its media data.
const THUMBNAIL: Range<usize> = 8..286;

fn decode(path: &Path, max_pixel: u32) -> Result<Pixels, MediaError> {
    visual_manager_media::decode(path, max_pixel, &AtomicBool::new(false))
}

fn probe(path: &Path) -> Result<Probe, MediaError> {
    visual_manager_media::probe(path, &AtomicBool::new(false))
}

fn size(pixels: &Pixels) -> (u32, u32) {
    (pixels.width, pixels.height)
}

/// The middle of each quadrant in reading order.
fn corners(pixels: &Pixels) -> [[u8; 4]; 4] {
    let (width, height) = size(pixels);
    [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| {
        let at = ((height * y / 4 * width + width * x / 4) * 4) as usize;
        let [b, g, r, a] = pixels.bgra[at..at + 4].try_into().unwrap();
        [r, g, b, a]
    })
}

#[track_caller]
fn assert_corners(pixels: &Pixels, expected: [[u8; 4]; 4]) {
    let actual = corners(pixels);
    let near = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 12;
    let same = actual.as_flattened().iter().zip(expected.as_flattened());
    assert!(same.into_iter().all(near), "{actual:?} is not {expected:?}");
}

/// Quadrants of red, green, blue and white.
fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(
            |at| match (at % width < width / 2, at / width < height / 2) {
                (true, true) => RED,
                (false, true) => GREEN,
                (true, false) => BLUE,
                (false, false) => WHITE,
            },
        )
        .collect();
    encode("public.jpeg", &Source::opaque(width, height, &rgba))
}

fn gray(width: u32, height: u32) -> Vec<u8> {
    let rgba = [128, 128, 128, 255].repeat((width * height) as usize);
    encode("public.jpeg", &Source::opaque(width, height, &rgba))
}

fn replace(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = bytes.windows(from.len()).position(|found| found == from);
    let at = at.expect("in the fixture");
    [&bytes[..at], to, &bytes[at + from.len()..]].concat()
}

#[test]
fn a_heic_thumbnail_is_used_up_to_its_own_size() {
    let directory = Directory::new();
    let path = directory.file("a.heic", HEIC);
    let probed = probe(&path).unwrap();
    assert_eq!((probed.width, probed.height), (1200, 1600));
    let embedded = probed.embedded.expect("a thumbnail");
    assert_eq!(embedded.side, 320);

    // Without the pixels of the image itself, only the thumbnail can be right.
    let start = HEIC.windows(4).position(|kind| kind == b"mdat").unwrap() + 4;
    let end = start + THUMBNAIL.end;
    let mut stripped = HEIC.to_vec();
    stripped[end..].fill(0);
    let stripped = directory.file("stripped.heic", stripped);
    for (side, expected) in [(64, (48, 64)), (256, (192, 256)), (320, (240, 320))] {
        for path in [&path, &stripped] {
            let pixels = decode(path, side).unwrap();
            assert_eq!(size(&pixels), expected);
            assert_corners(&pixels, TURNED[5]);
        }
    }
    let larger = decode(&path, 321).unwrap();
    assert_eq!(larger.height, 321);
    assert_corners(&larger, TURNED[5]);
    if let Ok(pixels) = decode(&stripped, 321) {
        assert_ne!(corners(&pixels), corners(&larger));
    }
}

#[test]
fn a_heic_thumbnail_that_does_not_belong_to_the_image_is_not_used() {
    let directory = Directory::new();
    let stripped = |bytes: Vec<u8>| {
        // The thumbnail is damaged, so using it would show.
        let start = bytes.windows(4).position(|kind| kind == b"mdat").unwrap() + 4;
        let mut bytes = bytes;
        bytes[start + THUMBNAIL.start..start + THUMBNAIL.end].fill(0);
        bytes
    };
    for (name, bytes) in [
        ("unrelated.heic", replace(HEIC, b"thmb", b"cdsc")),
        // Twice as wide as the image.
        (
            "shape.heic",
            replace(
                HEIC,
                &[0, 0, 1, 64, 0, 0, 0, 240],
                &[0, 0, 1, 64, 0, 0, 0, 120],
            ),
        ),
    ] {
        let path = directory.file(name, stripped(bytes));
        let pixels = decode(&path, 64).unwrap();
        assert_eq!(size(&pixels), (48, 64), "{name}");
        assert_corners(&pixels, TURNED[5]);
    }
}

#[test]
fn a_heic_file_cut_short_is_corrupt_even_if_its_thumbnail_is_whole() {
    let directory = Directory::new();
    for kept in [HEIC.len() - 1, HEIC.len() - 500, 2200, 1000] {
        let path = directory.file("a.heic", &HEIC[..kept]);
        for side in [64, 512] {
            let result = decode(&path, side).map(|pixels| size(&pixels));
            assert_eq!(result, Err(MediaError::Corrupt), "{kept} {side}");
        }
    }
}

#[test]
fn the_preview_of_a_raw_file_is_shown_upright() {
    let directory = Directory::new();
    let (preview, thumbnail) = (jpeg(600, 400), gray(160, 120));
    for (orientation, expected) in (1..).zip(TURNED) {
        for (name, bytes) in [
            ("a.arw", arw(orientation, &preview, &thumbnail)),
            ("a.DNG", dng(orientation, &[&preview], 2)),
        ] {
            let path = directory.file(name, bytes);
            let upright = |size: (u32, u32)| match orientation {
                5.. => (size.1, size.0),
                _ => size,
            };
            let probed = probe(&path).unwrap();
            assert_eq!((probed.width, probed.height), upright((600, 400)));
            assert_eq!(probed.format, Format::Raw);
            // The thumbnail has another shape, so it is not used for 64 either.
            for (side, expected_size) in [
                (64, (64, 43)),
                (300, (300, 200)),
                (600, (600, 400)),
                (4096, (600, 400)),
            ] {
                let pixels = decode(&path, side).unwrap();
                assert_eq!(
                    size(&pixels),
                    upright(expected_size),
                    "{name} {orientation}"
                );
                assert_corners(&pixels, expected);
                assert_eq!(pixels.fingerprint, probed.fingerprint);
            }
        }
    }
}

#[test]
fn the_smallest_raw_preview_that_is_large_enough_is_used() {
    let directory = Directory::new();
    let (large, small) = (jpeg(1200, 800), gray(300, 200));
    for previews in [[&large[..], &small], [&small, &large]] {
        let path = directory.file("a.dng", dng(1, &previews, 2));
        assert_eq!(probe(&path).unwrap().width, 1200);
        for (side, is_small) in [(64, true), (300, true), (301, false), (4096, false)] {
            let pixels = decode(&path, side).unwrap();
            assert_eq!(pixels.width, side.min(1200));
            assert_eq!(corners(&pixels)[0][1] > 100, is_small, "{side}");
        }
    }
}

#[test]
fn a_raw_preview_in_adobe_rgb_is_converted() {
    let directory = Directory::new();
    let rgba = [180, 100, 60, 255].repeat(300 * 200);
    let tagged = encode(
        "public.jpeg",
        &Source {
            // SAFETY: an immutable string exported by CoreGraphics.
            space: Some(unsafe { kCGColorSpaceDisplayP3 }),
            ..Source::opaque(300, 200, &rgba)
        },
    );
    // The previews of cameras have no profile.
    let mut plain = Vec::new();
    let rgb = [180, 100, 60].repeat(300 * 200);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut plain, 95)
        .encode(&rgb, 300, 200, image::ExtendedColorType::Rgb8)
        .unwrap();
    let color = |preview: &[u8], space| {
        let path = directory.file("a.dng", dng(1, &[preview], space));
        corners(&decode(&path, 300).unwrap())[0]
    };
    let near = |a: [u8; 4], b: [u8; 4]| (0..4).all(|at| a[at].abs_diff(b[at]) <= 3);
    assert!(near(color(&plain, 2), [180, 100, 60, 255]));
    assert!(color(&plain, 3)[0] > 195, "{:?}", color(&plain, 3));
    let profiled = tagged.windows(11).any(|name| name == b"ICC_PROFILE");
    assert!(profiled && near(color(&tagged, 3), color(&tagged, 2)));
}

#[test]
fn a_raw_file_without_a_usable_preview_is_unsupported() {
    let directory = Directory::new();
    let thumbnail = gray(160, 120);
    for (name, bytes) in [
        ("none.dng", dng(1, &[], 2)),
        ("small.arw", arw(1, &thumbnail, &thumbnail)),
        ("not-a-jpeg.dng", dng(1, &[&[0x55; 4096]], 2)),
    ] {
        let path = directory.file(name, bytes);
        assert_eq!(probe(&path).err(), Some(MediaError::Unsupported), "{name}");
        let decoded = decode(&path, 64).err();
        assert_eq!(decoded, Some(MediaError::Unsupported), "{name}");
    }
}

#[test]
fn a_raw_file_cut_short_before_the_end_of_its_preview_is_corrupt() {
    let directory = Directory::new();
    // The preview comes last.
    let mut tiff = Tiff::new(false);
    let preview = jpeg(600, 400);
    let entries = |at: u32| {
        [
            (259, SHORT, vec![6]),
            (513, LONG, vec![at]),
            (514, LONG, vec![preview.len() as u32]),
        ]
    };
    let first = tiff.directory(&entries(8 + 42), 0);
    assert_eq!(tiff.data(&preview), 8 + 42);
    let bytes = tiff.finish(first);
    let whole = directory.file("a.arw", &bytes);
    assert_eq!(size(&decode(&whole, 600).unwrap()), (600, 400));
    for kept in [0, 8, 20, 60, 400, bytes.len() - 1] {
        let path = directory.file("a.arw", &bytes[..kept]);
        let error = decode(&path, 64).err();
        assert_eq!(probe(&path).err(), error, "{kept}");
        assert_eq!(error, Some(MediaError::Corrupt), "{kept}");
    }
}

#[test]
fn a_raw_file_over_the_encoded_limit_shows_its_preview() {
    let directory = Directory::new();
    let path = directory.file("a.arw", arw(8, &jpeg(600, 400), &gray(160, 120)));
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.write_all_at(&[1], 3 << 30).unwrap();
    let probed = probe(&path).unwrap();
    assert_eq!((probed.width, probed.height), (400, 600));
    assert!(probed.embedded.unwrap().bytes < 1 << 20);
    assert!(working_bytes(&probed, 4096) < 8 << 20);
    assert_corners(&decode(&path, 512).unwrap(), TURNED[7]);
}

#[test]
fn a_file_only_named_like_a_raw_file_is_read_by_its_contents() {
    let directory = Directory::new();
    let path = directory.file("a.arw", jpeg(600, 400));
    let probed = probe(&path).unwrap();
    assert_eq!(
        (probed.format, probed.embedded),
        (Format::Jpeg, None::<Embedded>)
    );
    assert_corners(&decode(&path, 100).unwrap(), TURNED[0]);
}

/// Runs the scheduler of the app until nothing is left to do for one image shown
/// at this size, and returns what it decoded and the size of the result.
fn load(path: &Path, pixels: f64) -> (Vec<u32>, (u32, u32)) {
    const MIB: u64 = 1 << 20;
    let mut catalog = Catalog::default();
    let locator = Locator::new(path.to_owned());
    let observation = Observation {
        locator,
        file_key: None,
        revision: None,
    };
    let Reconciled::New { id: asset, .. } = catalog.observe(observation) else {
        panic!("a new asset");
    };
    let mut previews = Previews::new(Limits {
        held_bytes: 256 * MIB,
        working_bytes: 256 * MIB,
        patience: Duration::from_secs(60),
        jobs: 1,
        threads: 1,
        upload_bytes: 8 * MIB,
        parked_bytes: 48 * MIB,
    });
    let mut decoded = Vec::new();
    for _ in 0..10 {
        previews.want([Demand {
            asset,
            pixels,
            distance: 0.,
            selected: false,
            visible: true,
        }]);
        while let Some(job) = previews.dispatch() {
            let outcome = match job.work {
                Work::Probe => {
                    let probed = probe(path).unwrap();
                    let mib = |side| working_bytes(&probed, side).div_ceil(MIB) as u16;
                    Outcome::Probed(previews::Source {
                        width: probed.width,
                        height: probed.height,
                        fingerprint: probed.fingerprint,
                        decode_mib: TIERS.map(mib),
                    })
                }
                Work::Load(_) => Outcome::Missing,
                Work::Decode(side) => {
                    decoded.push(side);
                    assert!(decoded.len() < 10, "asks again and again");
                    let preview = decode(path, side).unwrap();
                    Outcome::Decoded {
                        fingerprint: preview.fingerprint,
                        bytes: preview.bgra.len() as u64,
                        preview: size(&preview),
                    }
                }
            };
            previews.complete(job.id, outcome);
        }
    }
    assert!(previews.is_settled());
    let shown = *previews.paint(asset, pixels).unwrap();
    (decoded, shown)
}

#[test]
fn the_scheduler_is_content_with_the_largest_embedded_preview() {
    let directory = Directory::new();
    let raw = directory.file("a.arw", arw(8, &jpeg(600, 400), &gray(160, 120)));
    assert_eq!(load(&raw, 200.), (vec![256], (171, 256)));
    // The first request is made before the size is known.
    assert_eq!(load(&raw, 9000.), (vec![4096, 1024], (400, 600)));
    // A thumbnail does not limit the image.
    let heic = directory.file("a.heic", HEIC);
    assert_eq!(load(&heic, 200.), (vec![256], (192, 256)));
    assert_eq!(load(&heic, 9000.), (vec![4096, 2048], (1200, 1600)));
}

/// As apps on macOS and iOS write one, with a thumbnail and with transparency.
fn transparent_heic(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut pixels = rgba.to_vec();
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
    // SAFETY: the buffer has the given size and outlives the context.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    };
    let image = CGBitmapContextCreateImage(context.as_deref()).unwrap();
    let data = CFMutableData::new(None, 0).unwrap();
    let kind = CFString::from_static_str("public.heic");
    // SAFETY: the property is a boolean, as documented.
    unsafe {
        let properties = CFDictionary::<CFString, CFType>::from_slices(
            &[kCGImageDestinationEmbedThumbnail],
            &[CFBoolean::new(true).as_ref()],
        );
        let target = CGImageDestination::with_data(&data, &kind, 1, None).unwrap();
        target.add_image(&image, Some(properties.as_opaque()));
        assert!(target.finalize());
    }
    data.to_vec()
}

#[test]
fn a_transparent_heic_is_transparent_at_every_size() {
    let directory = Directory::new();
    let half = |index| match index % 1600 < 800 {
        true => [0, 0, 0, 0],
        false => [255, 0, 0, 255],
    };
    let rgba: Vec<u8> = (0..1600 * 1200).flat_map(half).collect();
    let bytes = transparent_heic(1600, 1200, &rgba);
    assert!(bytes.windows(4).any(|kind| kind == b"thmb"));
    let path = directory.file("cut-out.heic", bytes);
    assert_eq!(probe(&path).unwrap().embedded, None);
    for side in [64, 256, 1024] {
        let pixels = decode(&path, side).unwrap();
        let row = pixels.width as usize * 4;
        let middle = &pixels.bgra[row * (pixels.height as usize / 2)..][..row];
        assert_eq!(middle[row / 4 / 4 * 4 + 3], 0, "{side}");
        assert_eq!(middle[row / 4 * 3 / 4 * 4 + 3], 255, "{side}");
    }
}

/// Some cameras store a small preview of fixed shape, with bars around the image.
#[test]
fn a_raw_preview_with_bars_is_not_shown() {
    let directory = Directory::new();
    let path = directory.file("bars.arw", arw(1, &jpeg(640, 480), &jpeg(160, 120)));
    assert_eq!(probe(&path).err(), Some(MediaError::Unsupported));
    assert_eq!(decode(&path, 640).err(), Some(MediaError::Unsupported));
}

#[test]
fn a_damaged_small_raw_preview_does_not_hide_the_large_one() {
    let directory = Directory::new();
    let (large, mut small) = (jpeg(1200, 800), jpeg(300, 200));
    let end = small.len();
    small[end - 200..].fill(0);
    let path = directory.file("a.dng", dng(1, &[&large, &small], 2));
    assert_eq!(size(&decode(&path, 256).unwrap()), (256, 171));
}
