//! Which files belong to one photo.
#![cfg(target_os = "macos")]

mod support;

use std::{path::Path, sync::atomic::AtomicBool};

use objc2_core_foundation::{CFDictionary, CFMutableData, CFString, CFType};
use objc2_image_io::{
    CGImageDestination, CGImageSource, kCGImagePropertyExifDateTimeOriginal,
    kCGImagePropertyExifDictionary, kCGImagePropertyExifSubsecTimeOriginal,
    kCGImagePropertyMakerAppleDictionary, kCGImagePropertyTIFFDictionary, kCGImagePropertyTIFFMake,
    kCGImagePropertyTIFFModel,
};
use support::{Directory, Source, encode, raw::arw};
use visual_manager_media::{Evidence, MediaError, Pairing, evidence};

fn read(path: &Path) -> Evidence {
    evidence(path, &AtomicBool::new(false)).unwrap()
}

type Group = CFDictionary<CFString, CFString>;

/// A JPEG with this time, fraction of a second and content identifier, taken
/// with the camera of the RAW fixture.
fn jpeg(size: (u32, u32), time: &str, fraction: Option<&str>, identifier: &str) -> Vec<u8> {
    let rgba = [90, 90, 90, 255].repeat((size.0 * size.1) as usize);
    let plain = encode("public.jpeg", &Source::opaque(size.0, size.1, &rgba));
    let string = CFString::from_str;
    let data = CFMutableData::new(None, 0).unwrap();
    // SAFETY: the dictionaries hold the keys and values ImageIO documents.
    unsafe {
        let fraction = fraction.map(string);
        let time = string(time);
        let mut exif = vec![(kCGImagePropertyExifDateTimeOriginal, &*time)];
        if let Some(fraction) = &fraction {
            exif.push((kCGImagePropertyExifSubsecTimeOriginal, fraction));
        }
        let (keys, values): (Vec<_>, Vec<_>) = exif.into_iter().unzip();
        let exif = Group::from_slices(&keys, &values);
        let camera = Group::from_slices(
            &[kCGImagePropertyTIFFMake, kCGImagePropertyTIFFModel],
            &[&*string("Maker"), &*string("Model 1")],
        );
        let apple = Group::from_slices(&[&*string("17")], &[&*string(identifier)]);
        let as_type = |group: &Group| -> *const CFType { (&raw const *group).cast() };
        let properties = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCGImagePropertyExifDictionary,
                kCGImagePropertyTIFFDictionary,
                kCGImagePropertyMakerAppleDictionary,
            ],
            &[&*as_type(&exif), &*as_type(&camera), &*as_type(&apple)],
        );
        let source =
            CGImageSource::with_data(&objc2_core_foundation::CFData::from_bytes(&plain), None);
        let kind = string("public.jpeg");
        let destination = CGImageDestination::with_data(&data, &kind, 1, None).unwrap();
        let image = source.unwrap().image_at_index(0, None).unwrap();
        destination.add_image(&image, Some(properties.as_opaque()));
        assert!(destination.finalize());
    }
    data.to_vec()
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
}

/// A movie with its metadata at the end, as an iPhone writes it.
fn movie(identifier: &str) -> Vec<u8> {
    let names = [
        "com.apple.quicktime.make",
        "com.apple.quicktime.content.identifier",
    ];
    let keys: Vec<u8> = names
        .iter()
        .flat_map(|name| boxed(b"mdta", name.as_bytes()))
        .collect();
    let value = |text: &str| {
        boxed(
            b"data",
            &[&[0, 0, 0, 1, 0, 0, 0, 0], text.as_bytes()].concat(),
        )
    };
    let list = [
        boxed(&1_u32.to_be_bytes(), &value("Maker")),
        boxed(&2_u32.to_be_bytes(), &value(identifier)),
    ];
    let meta = [
        boxed(b"hdlr", &[0; 24]),
        boxed(b"keys", &[&[0, 0, 0, 0, 0, 0, 0, 2], &keys[..]].concat()),
        boxed(b"ilst", &list.concat()),
    ];
    let moov = [boxed(b"mvhd", &[0; 100]), boxed(b"meta", &meta.concat())];
    [
        boxed(b"ftyp", b"qt  "),
        boxed(b"mdat", &[1; 5000]),
        boxed(b"moov", &moov.concat()),
    ]
    .concat()
}

/// As long as the real ones. ImageIO pads shorter ones when it writes them.
const FIRST: &str = "00000000-0000-0000-0000-00000000000A";
const SECOND: &str = "00000000-0000-0000-0000-00000000000B";
const TIME: &str = "2026:01:02 03:04:05";

#[test]
fn a_live_photo_is_recognized_by_its_identifier_only() {
    let directory = Directory::new();
    let image = jpeg((60, 40), TIME, None, FIRST);
    let image = read(&directory.file("a.jpg", image));
    let of = |name, identifier| read(&directory.file(name, movie(identifier)));
    assert_eq!(image.pairing(&of("other.mov", FIRST)), Pairing::Confirmed);
    assert_eq!(of("other.MOV", FIRST).pairing(&image), Pairing::Confirmed);
    // The same name is not enough.
    assert_eq!(image.pairing(&of("a.mov", SECOND)), Pairing::Unrelated);
    assert_eq!(image.pairing(&of("a.mov", "")), Pairing::Unrelated);
    assert_eq!(image.pairing(&image), Pairing::Unrelated);
}

#[test]
fn a_raw_file_and_its_jpeg_need_the_same_camera_and_moment() {
    let directory = Directory::new();
    let rgba = [90, 90, 90, 255].repeat(600 * 400);
    let preview = encode("public.jpeg", &Source::opaque(600, 400, &rgba));
    let raw = read(&directory.file("a.arw", arw(1, &preview, &preview)));
    let later = "2026:01:02 03:04:06";
    for (name, size, time, fraction, expected) in [
        ("a.jpg", (300, 200), TIME, Some("678"), Pairing::Confirmed),
        ("b.jpg", (300, 200), TIME, Some("678"), Pairing::Probable),
        ("a.jpg", (300, 300), TIME, Some("678"), Pairing::Probable),
        ("a.jpg", (300, 200), TIME, None, Pairing::Probable),
        ("b.jpg", (300, 200), TIME, None, Pairing::Unrelated),
        ("a.jpg", (300, 200), TIME, Some("679"), Pairing::Unrelated),
        ("a.jpg", (300, 200), later, Some("678"), Pairing::Unrelated),
    ] {
        let image = read(&directory.file(name, jpeg(size, time, fraction, "A")));
        assert_eq!(
            raw.pairing(&image),
            expected,
            "{name} {size:?} {time} {fraction:?}"
        );
        assert_eq!(image.pairing(&raw), expected);
    }
    // Without metadata there is only the name.
    let plain = read(&directory.file("a.jpg", &preview));
    assert_eq!(raw.pairing(&plain), Pairing::Unrelated);
}

#[test]
fn damaged_files_give_no_evidence() {
    let directory = Directory::new();
    let image = read(&directory.file("a.jpg", jpeg((60, 40), TIME, None, FIRST)));
    let whole = movie(FIRST);
    let mut random = 1_u32;
    for round in 0..3000 {
        let mut bytes = whole.clone();
        for _ in 0..3 {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            // Anywhere but in the pixels.
            let at = random as usize % (bytes.len() - 5000);
            let at = if at < 20 { at } else { at + 5000 };
            bytes[at] = (random >> 24) as u8;
        }
        if round % 3 == 0 {
            bytes.truncate(random as usize % whole.len());
        }
        let _ = read(&directory.file("a.mov", bytes)).pairing(&image);
    }
    let result = evidence(&directory.file("a.txt", "text"), &AtomicBool::new(false));
    assert_eq!(result.err(), Some(MediaError::Unsupported));
}
