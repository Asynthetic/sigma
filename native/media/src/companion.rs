//! Tells whether two files are parts of one photo: the still image and movie of
//! a Live Photo, or a RAW file and the JPEG or HEIC taken with it.
//!
//! This only reads and advises. Nothing is merged, moved or written.

use std::{ffi::OsString, path::Path, sync::atomic::AtomicBool};

use objc2::rc::autoreleasepool;

use crate::{
    HEADER_BYTES, MediaError, Source, has_extension, is_raw, movie, open, proceed, raw, read,
    same_shape, supported, unchanged,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    /// Both carry the same content identifier, or everything known about a RAW
    /// file and an image agrees: camera, time to a fraction of a second,
    /// proportions and name.
    Confirmed,
    /// Same camera and second, and either the fraction or the name agrees.
    Probable,
    /// No reason to think that they belong together. Equal names are none.
    Unrelated,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image,
    Raw,
    Movie,
}

/// When and with what a picture was taken.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Capture {
    /// As in EXIF, in the local time of the camera.
    pub time: Option<String>,
    pub fraction: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub content_identifier: Option<String>,
}

/// What one file says about itself. It has no `Debug`, because it is private.
#[derive(Clone)]
pub struct Evidence {
    kind: Kind,
    /// The file name without its extension.
    name: OsString,
    size: Option<(u32, u32)>,
    capture: Capture,
}

/// Reads what [`Evidence::pairing`] compares, from an image, a RAW file or a
/// QuickTime movie. Only metadata is read. What is missing is not an error.
pub fn evidence(path: &Path, cancelled: &AtomicBool) -> Result<Evidence, MediaError> {
    proceed(cancelled)?;
    let kind = match path {
        _ if has_extension(path, &["mov"]) => Kind::Movie,
        _ if is_raw(path) => Kind::Raw,
        _ if supported(path) => Kind::Image,
        _ => return Err(MediaError::Unsupported),
    };
    let (mut file, fingerprint) = open(path)?;
    let bytes = fingerprint.size;
    let (size, capture) = match kind {
        Kind::Movie => {
            let content_identifier = movie::content_identifier(&file, bytes)?;
            let capture = Capture {
                content_identifier,
                ..Capture::default()
            };
            (None, capture)
        }
        Kind::Raw => {
            let found = match raw::locate(&file, bytes) {
                Err(error @ MediaError::Unavailable(_)) => return Err(error),
                found => found.ok().flatten(),
            };
            let size = found.map(|raw| raw.shown());
            (size, raw::capture(&file, bytes)?)
        }
        Kind::Image => {
            let start = read(&mut file, bytes.min(HEADER_BYTES), || proceed(cancelled))?;
            autoreleasepool(|_| {
                let source = Source::new(start)?;
                let size = source.header().ok();
                let size = size.map(|header| (header.width, header.height));
                Ok((size, source.capture()))
            })?
        }
    };
    unchanged(&file, fingerprint)?;
    Ok(Evidence {
        kind,
        name: path.file_stem().unwrap_or_default().to_owned(),
        size,
        capture,
    })
}

impl Evidence {
    pub fn pairing(&self, other: &Self) -> Pairing {
        match (self.kind, other.kind) {
            (Kind::Image, Kind::Movie) | (Kind::Movie, Kind::Image) => self.live_photo(other),
            (Kind::Image, Kind::Raw) | (Kind::Raw, Kind::Image) => self.same_shot(other),
            _ => Pairing::Unrelated,
        }
    }

    fn live_photo(&self, other: &Self) -> Pairing {
        let of = |evidence: &Self| evidence.capture.content_identifier.clone();
        match known_and_equal(of(self), of(other)) {
            true => Pairing::Confirmed,
            false => Pairing::Unrelated,
        }
    }

    fn same_shot(&self, other: &Self) -> Pairing {
        let (a, b) = (self.capture.clone(), other.capture.clone());
        let fractions = a.fraction.is_some() && b.fraction.is_some();
        let same_fraction = known_and_equal(a.fraction, b.fraction);
        if !known_and_equal(a.time, b.time)
            || !known_and_equal(a.model, b.model)
            || a.make != b.make
            || (fractions && !same_fraction)
        {
            return Pairing::Unrelated;
        }
        let same_name = self.name == other.name;
        let shape = self.size.zip(other.size);
        let alike = shape.is_some_and(|(a, b)| same_shape(a, b));
        match (same_fraction, same_name) {
            (true, true) if alike => Pairing::Confirmed,
            // A burst has several pictures in one second.
            (false, false) => Pairing::Unrelated,
            _ => Pairing::Probable,
        }
    }
}

fn known_and_equal(a: Option<String>, b: Option<String>) -> bool {
    a.is_some() && a == b
}
