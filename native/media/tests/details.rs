//! What the inspector learns about a file, against files made for it.
#![cfg(target_os = "macos")]

mod support;

use std::{fs, path::Path, sync::atomic::AtomicBool};

use support::{
    Directory, Source, encode,
    raw::{self, ASCII, Entry, LONG, RATIO, SHORT, Tiff},
};
use visual_manager_media::{
    Details, Format, MAX_ENCODED_BYTES, MediaError, Origin, Shot, details, probe,
};

static NEVER: AtomicBool = AtomicBool::new(false);

fn read(path: &Path) -> Details {
    details(path, &NEVER).unwrap()
}

fn text(tag: u16, text: &str) -> Entry {
    let characters = text.bytes().chain([0]).map(u32::from);
    (tag, ASCII, characters.collect())
}

/// What a camera writes, with these entries added to the first directory.
fn notes(tiff: &mut Tiff, orientation: u32, more: &[Entry]) -> u32 {
    let camera = tiff.directory(
        &[
            (0x829a, RATIO, vec![1, 320]),
            (0x829d, RATIO, vec![18, 10]),
            (0x8827, SHORT, vec![125]),
            text(0x9003, "2026:12:18 17:03:22"),
            text(0x9011, "-08:00"),
            (0x920a, RATIO, vec![24, 1]),
            (0xa405, SHORT, vec![36]),
            text(0xa434, "24mm F1.8"),
        ],
        0,
    );
    let place = tiff.directory(
        &[
            text(1, "N"),
            (2, RATIO, vec![37, 1, 47, 1, 0, 1]),
            text(3, "W"),
            (4, RATIO, vec![122, 1, 24, 1, 0, 1]),
        ],
        0,
    );
    let mut main = vec![
        text(0x010f, "Maker"),
        text(0x0110, "Model 1"),
        (0x0112, SHORT, vec![orientation]),
        (0x8769, LONG, vec![camera]),
        (0x8825, LONG, vec![place]),
    ];
    main.extend_from_slice(more);
    main.sort_by_key(|entry| entry.0);
    tiff.directory(&main, 0)
}

fn exif(orientation: u32) -> Vec<u8> {
    let mut tiff = Tiff::new(false);
    let first = notes(&mut tiff, orientation, &[]);
    tiff.finish(first)
}

/// A gray JPEG with these segments after its start.
fn jpeg(width: u32, height: u32, segments: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let rgba = vec![128; (width * height * 4) as usize];
    let plain = encode("public.jpeg", &Source::opaque(width, height, &rgba));
    let mut file = plain[..2].to_vec();
    for (marker, body) in segments {
        file.extend([0xff, *marker]);
        file.extend((body.len() as u16 + 2).to_be_bytes());
        file.extend(body);
    }
    file.extend(&plain[2..]);
    file
}

fn with_exif(width: u32, height: u32, orientation: u32) -> Vec<u8> {
    let body = [b"Exif\0\0", &exif(orientation)[..]].concat();
    jpeg(width, height, &[(0xe1, body)])
}

fn assert_shot(shot: &Shot, orientation: u8) {
    assert_eq!(shot.camera().unwrap(), "Maker Model 1");
    assert_eq!(shot.lens.as_deref(), Some("24mm F1.8"));
    assert_eq!(shot.settings().unwrap(), "1/320 s · ƒ/1.8 · ISO 125");
    assert_eq!(shot.focal().unwrap(), "24 mm (36 mm equivalent)");
    assert_eq!(shot.time().unwrap(), "2026-12-18 17:03:22 (-08:00)");
    assert_eq!(shot.orientation, Some(orientation));
    assert!(shot.has_location);
}

#[test]
fn a_photo_is_described_like_the_portable_reader_would() {
    let directory = Directory::new();
    let bytes = with_exif(60, 40, 6);
    let path = directory.file("a.jpg", &bytes);
    let found = read(&path);
    assert_eq!((found.width, found.height), (40, 60), "upright");
    assert_eq!(
        (found.format.as_str(), found.origin),
        ("JPEG", Origin::Image)
    );
    assert_shot(&found.shot, 6);
    let exif = visual_manager_core::details::exif_in_jpeg(&bytes).unwrap();
    assert_eq!(Shot::parse(exif), found.shot);
    assert!(found.profile.unwrap().contains("sRGB"));
    assert_eq!(found.fingerprint, probe(&path, &NEVER).unwrap().fingerprint);
    assert_eq!(fs::read(&path).unwrap(), bytes, "only read");
    // The place is known to the file, and nobody else.
    let shown = format!("{:?}", read(&path).lines());
    assert!(
        !shown.contains("122") && shown.contains("Location"),
        "{shown}"
    );
}

#[test]
fn what_a_file_does_not_say_is_missing_and_not_made_up() {
    let directory = Directory::new();
    let rgba = vec![200; 30 * 20 * 4];
    for (kind, name, format) in [
        ("public.png", "a.png", "PNG"),
        ("public.heic", "a.heic", "HEIC"),
        ("public.tiff", "a.tiff", "TIFF"),
        ("com.compuserve.gif", "a.gif", "GIF"),
    ] {
        let mut source = Source::opaque(30, 20, &rgba);
        source.orientation = matches!(format, "HEIC" | "TIFF").then_some(8);
        let found = read(&directory.file(name, encode(kind, &source)));
        assert_eq!(found.format, format);
        let expected = match source.orientation {
            Some(_) => (20, 30),
            None => (30, 20),
        };
        assert_eq!((found.width, found.height), expected, "{format}");
        let shot = &found.shot;
        assert_eq!(
            (shot.camera(), shot.settings(), shot.time()),
            (None, None, None)
        );
        assert!(!shot.has_location);
    }
}

#[test]
fn a_raw_file_tells_its_preview_from_its_sensor() {
    let directory = Directory::new();
    let preview = jpeg(600, 400, &[]);
    let thumbnail = jpeg(160, 120, &[]);
    let path = directory.file("a.arw", raw::arw(8, &preview, &thumbnail));
    let found = read(&path);
    assert_eq!(found.format, "ARW RAW");
    assert_eq!((found.width, found.height), (400, 600));
    let raw = Some((2648, 3968));
    assert_eq!(found.origin, Origin::Embedded { raw });
    assert_eq!(found.shot.camera().unwrap(), "Maker Model 1");
    // The same size that the canvas gets.
    let probe = probe(&path, &NEVER).unwrap();
    assert_eq!((probe.width, probe.height), (found.width, found.height));
    assert_eq!(probe.format, Format::Raw);

    let bare = directory.file("b.arw", raw::arw(1, &jpeg(160, 120, &[]), &thumbnail));
    assert_eq!(details(&bare, &NEVER), Err(MediaError::Unsupported));
    let photo = directory.file("c.dng", with_exif(60, 40, 1));
    assert_eq!(read(&photo).origin, Origin::Image, "only named like one");
}

#[test]
fn a_huge_tiff_with_its_directory_far_behind_is_not_read_whole() {
    let directory = Directory::new();
    let mut tiff = Tiff::new(true);
    // Behind everything that is read at once.
    tiff.bytes.resize(5 << 20, 0);
    let first = notes(
        &mut tiff,
        3,
        &[
            (256, LONG, vec![9_000]),
            (257, LONG, vec![7_000]),
            (258, SHORT, vec![8]),
        ],
    );
    let path = directory.file("a.tif", tiff.finish(first));
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(MAX_ENCODED_BYTES + 1).unwrap();
    // This one has to read all of it.
    assert_eq!(probe(&path, &NEVER), Err(MediaError::TooLarge));
    let found = read(&path);
    assert_eq!((found.width, found.height), (9_000, 7_000));
    assert_shot(&found.shot, 3);
}

#[test]
fn damage_and_changes_are_errors_and_cancelling_stops() {
    let directory = Directory::new();
    let bytes = with_exif(60, 40, 1);
    for (name, length) in [("empty.jpg", 0), ("start.jpg", 20)] {
        let path = directory.file(name, &bytes[..length]);
        let error = details(&path, &NEVER).unwrap_err();
        assert!(
            matches!(error, MediaError::Corrupt | MediaError::Unsupported),
            "{name}: {error:?}"
        );
    }
    let path = directory.file("a.jpg", &bytes);
    let cancelled = AtomicBool::new(true);
    assert_eq!(details(&path, &cancelled), Err(MediaError::Cancelled));
    let missing = details(&directory.path("b.jpg"), &NEVER);
    assert!(matches!(missing, Err(MediaError::Unavailable(_))));
    let note = directory.file("a.txt", "text");
    assert_eq!(details(&note, &NEVER), Err(MediaError::Unsupported));
}
