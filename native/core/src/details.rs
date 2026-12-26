//! What a file says about the picture in it, for the user to read.
//!
//! Each media library fills in [`Details`] from the parts of a file that it knows
//! how to find. The camera's notes are EXIF, which is a TIFF structure wherever it
//! is stored, and [`Shot::read`] reads that from any place in small pieces. All of
//! it comes from the file and may be wrong, so nothing is trusted to be there, to
//! be finite or to be short.
//!
//! Where a picture was taken is not kept. [`Shot::has_location`] only says that the
//! file knows.

use std::time::Duration;

use crate::{geometry::Turn, identity::Fingerprint};

/// Longer names are cut.
const MAX_TEXT: usize = 100;
/// More entries than any camera writes into one directory.
const MAX_ENTRIES: u16 = 1_000;

/// Where the pixels on the canvas come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The image of the file itself.
    Image,
    /// A smaller JPEG that the camera or converter stored in a RAW file. The RAW
    /// image, whose size this is if known, is not developed.
    Embedded { raw: Option<(u32, u32)> },
    /// A frame of a video.
    Frame,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub codec: String,
    pub duration: Option<Duration>,
    pub frame_rate: Option<f64>,
    pub is_hdr: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Details {
    /// The revision of the file that all of this was read from.
    pub fingerprint: Fingerprint,
    /// The encoding found in the file, whatever its name.
    pub format: String,
    /// The most that can be shown, upright.
    pub width: u32,
    pub height: u32,
    pub origin: Origin,
    /// Name of the color profile.
    pub profile: Option<String>,
    pub shot: Shot,
    pub video: Option<Video>,
}

/// What the camera noted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shot {
    /// An EXIF orientation, 1 to 8.
    pub orientation: Option<u8>,
    /// Local time as EXIF writes it, `2026:12:18 17:03:22`.
    pub taken: Option<String>,
    /// Difference to UTC, `-08:00`.
    pub zone: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    /// In seconds.
    pub exposure: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    /// In millimeters.
    pub focal_length: Option<f64>,
    /// The same for a full-frame sensor.
    pub equivalent: Option<u32>,
    pub has_location: bool,
}

/// Text from a file, fit to be shown in one line.
pub fn clean(text: &str) -> Option<String> {
    let text = text.split('\0').next().unwrap_or_default();
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TEXT)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A number that can be measured.
pub fn measured(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    /// The value itself, or its place if it does not fit.
    field: [u8; 4],
}

/// Reads a TIFF structure through a function that returns that many bytes from an
/// offset, or nothing where the file has none.
struct Reader<'a> {
    bytes: &'a mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
    big_endian: bool,
}

impl Reader<'_> {
    fn u16(&self, bytes: &[u8]) -> u16 {
        let bytes = [bytes[0], bytes[1]];
        match self.big_endian {
            true => u16::from_be_bytes(bytes),
            false => u16::from_le_bytes(bytes),
        }
    }

    fn u32(&self, bytes: &[u8]) -> u32 {
        let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
        match self.big_endian {
            true => u32::from_be_bytes(bytes),
            false => u32::from_le_bytes(bytes),
        }
    }

    fn directory(&mut self, at: u32) -> Option<Vec<Entry>> {
        let count = (self.bytes)(at.into(), 2)?;
        let count = self.u16(&count);
        if count > MAX_ENTRIES {
            return None;
        }
        let entries = (self.bytes)(u64::from(at) + 2, usize::from(count) * 12)?;
        let entries = entries.as_chunks::<12>().0.iter().map(|entry| Entry {
            tag: self.u16(entry),
            kind: self.u16(&entry[2..]),
            count: self.u32(&entry[4..]),
            field: [entry[8], entry[9], entry[10], entry[11]],
        });
        Some(entries.collect())
    }

    fn text(&mut self, entry: &Entry) -> Option<String> {
        // Some cameras write UTF-8, which has a type of its own since EXIF 3.
        if !matches!(entry.kind, 2 | 129) {
            return None;
        }
        // Four bytes for each character that is kept.
        let length = (entry.count as usize).min(4 * MAX_TEXT);
        let place = self.u32(&entry.field);
        let bytes = match length {
            ..=4 => entry.field[..length].to_vec(),
            _ => (self.bytes)(place.into(), length)?,
        };
        clean(&String::from_utf8_lossy(&bytes))
    }

    fn integer(&self, entry: &Entry) -> Option<u32> {
        match entry.kind {
            3 if entry.count > 2 => None,
            3 if entry.count > 0 => Some(self.u16(&entry.field).into()),
            4 if entry.count == 1 => Some(self.u32(&entry.field)),
            _ => None,
        }
    }

    fn rational(&mut self, entry: &Entry) -> Option<f64> {
        if entry.kind != 5 || entry.count == 0 {
            return None;
        }
        let place = self.u32(&entry.field);
        let bytes = (self.bytes)(place.into(), 8)?;
        measured(f64::from(self.u32(&bytes)) / f64::from(self.u32(&bytes[4..])))
    }
}

impl Shot {
    /// Reads EXIF that begins at offset zero of whatever `bytes` reads from. What is
    /// missing or damaged is left out.
    pub fn read(bytes: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Self {
        let mut shot = Self::default();
        let Some(head) = bytes(0, 8) else {
            return shot;
        };
        let mut reader = Reader {
            bytes,
            big_endian: head.starts_with(b"MM"),
        };
        if !(head.starts_with(b"II*\0") || head.starts_with(b"MM\0*")) {
            return shot;
        }
        let first = reader.u32(&head[4..]);
        let (mut camera, mut location) = (None, None);
        for entry in reader.directory(first).unwrap_or_default() {
            match entry.tag {
                0x010f => shot.make = reader.text(&entry),
                0x0110 => shot.model = reader.text(&entry),
                0x0112 => {
                    let value = reader.integer(&entry);
                    shot.orientation = value.filter(|v| (1..=8).contains(v)).map(|v| v as u8);
                }
                0x8769 => camera = reader.integer(&entry),
                0x8825 => location = reader.integer(&entry),
                _ => {}
            }
        }
        let mut recommended = None;
        let camera = camera.and_then(|at| reader.directory(at));
        for entry in camera.unwrap_or_default() {
            match entry.tag {
                0x829a => shot.exposure = reader.rational(&entry),
                0x829d => shot.f_number = reader.rational(&entry),
                0x8827 => shot.iso = reader.integer(&entry),
                0x8832 => recommended = reader.integer(&entry),
                0x9003 => shot.taken = reader.text(&entry),
                0x9011 => shot.zone = reader.text(&entry),
                0x920a => shot.focal_length = reader.rational(&entry),
                0xa405 => shot.equivalent = reader.integer(&entry),
                0xa434 => shot.lens = reader.text(&entry),
                _ => {}
            }
        }
        // The older field ends at this value and then refers to the other.
        shot.iso = match shot.iso {
            Some(0xffff) => recommended.or(shot.iso),
            iso => iso.or(recommended),
        };
        shot.iso = shot.iso.filter(|&iso| iso > 0);
        shot.equivalent = shot.equivalent.filter(|&length| length > 0);
        let location = location.and_then(|at| reader.directory(at));
        let latitude = |entry: &Entry| entry.tag == 2 && entry.count > 0;
        shot.has_location = location.unwrap_or_default().iter().any(latitude);
        shot
    }

    /// Reads EXIF that is in memory as a whole.
    pub fn parse(exif: &[u8]) -> Self {
        Self::read(&mut |at, length| {
            let start = usize::try_from(at).ok()?;
            Some(exif.get(start..start.checked_add(length)?)?.to_vec())
        })
    }

    /// Brand and model, without saying the brand twice.
    pub fn camera(&self) -> Option<String> {
        let (make, model) = match (&self.make, &self.model) {
            (Some(make), Some(model)) => (make, model),
            (one, other) => return one.clone().or(other.clone()),
        };
        let brand = make.split_whitespace().next().unwrap_or_default();
        match model.to_lowercase().starts_with(&brand.to_lowercase()) {
            true => Some(model.clone()),
            false => Some(format!("{make} {model}")),
        }
    }

    /// Exposure time, aperture and sensitivity, as far as they are known.
    pub fn settings(&self) -> Option<String> {
        let time = self.exposure.map(|seconds| match seconds {
            // 0.3 seconds is not a third of a second on a camera.
            ..0.26 => format!("1/{:.0} s", 1.0 / seconds),
            _ => format!("{} s", decimal(seconds)),
        });
        let aperture = self.f_number.map(|number| format!("ƒ/{}", decimal(number)));
        let iso = self.iso.map(|iso| format!("ISO {iso}"));
        let parts: Vec<_> = [time, aperture, iso].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    pub fn focal(&self) -> Option<String> {
        let length = self.focal_length.map(|mm| format!("{} mm", decimal(mm)));
        // Not worth saying when it is the same.
        let same = |mm: &u32| {
            self.focal_length
                .is_some_and(|f| (f - f64::from(*mm)).abs() < 1.0)
        };
        let equivalent = self.equivalent.filter(|mm| !same(mm));
        match (length, equivalent) {
            (Some(length), Some(mm)) => Some(format!("{length} ({mm} mm equivalent)")),
            (None, Some(mm)) => Some(format!("{mm} mm equivalent")),
            (length, None) => length,
        }
    }

    /// Date and time where the picture was taken.
    pub fn time(&self) -> Option<String> {
        let taken = self.taken.as_deref()?;
        // Cameras whose clock was never set write zeros or blanks.
        if !taken.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
            return None;
        }
        let date = match taken.split_once(' ') {
            Some((date, time)) => format!("{} {time}", date.replace(':', "-")),
            None => taken.to_owned(),
        };
        Some(match &self.zone {
            Some(zone) => format!("{date} ({zone})"),
            None => date,
        })
    }

    /// What the file asks viewers to do with its pixels, which has been done.
    pub fn turned(&self) -> Option<&'static str> {
        Some(match self.orientation? {
            1 => "Upright",
            2 => "Mirrored",
            3 => "Turned 180°",
            4 => "Mirrored and turned 180°",
            5 => "Mirrored and turned 90° left",
            6 => "Turned 90° right",
            7 => "Mirrored and turned 90° right",
            _ => "Turned 90° left",
        })
    }
}

/// At most one digit after the point.
fn decimal(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}

/// The EXIF in a JPEG, or in the first part of one.
pub fn exif_in_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    let mut rest = bytes.strip_prefix(b"\xff\xd8")?;
    loop {
        // Any number of these may fill the space before a marker.
        let filled = rest.iter().position(|&byte| byte != 0xff)?;
        let marker = rest[filled];
        // Pixels follow, or the end.
        if filled == 0 || matches!(marker, 0xda | 0xd9) {
            return None;
        }
        let segment = &rest[filled + 1..];
        let length = usize::from(u16::from_be_bytes([*segment.first()?, *segment.get(1)?]));
        let body = segment.get(2..length)?;
        if marker == 0xe1
            && let Some(exif) = body.strip_prefix(b"Exif\0\0")
        {
            return Some(exif);
        }
        rest = &segment[length..];
    }
}

/// The name in an ICC profile.
pub fn profile_name(profile: &[u8]) -> Option<String> {
    let number = |at: usize| {
        let bytes = profile.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    let count = number(128)?.min(100);
    let entry = (0..count)
        .map(|index| 132 + index * 12)
        .find(|&at| profile.get(at..at + 4) == Some(b"desc"))?;
    let at = number(entry + 4)?;
    match profile.get(at..at.checked_add(4)?)? {
        b"desc" => {
            let length = number(at + 8)?;
            let text = profile.get(at + 12..(at + 12).checked_add(length)?)?;
            clean(&String::from_utf8_lossy(text))
        }
        // Any language will do, and the first one is usually English.
        b"mluc" => {
            let (length, from) = (number(at + 20)?, number(at + 24)?);
            let start = at.checked_add(from)?;
            let text = profile.get(start..start.checked_add(length)?)?;
            let units = text
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| u16::from_be_bytes(b));
            clean(&String::from_utf16_lossy(&units.collect::<Vec<_>>()))
        }
        _ => None,
    }
}

/// One line of the inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub label: &'static str,
    /// Nothing if the file does not say.
    pub value: Option<String>,
}

fn size((width, height): (u32, u32)) -> String {
    format!("{width} × {height}")
}

impl Details {
    /// What to tell the user, in order. Fields that this kind of file usually has are
    /// listed even if this one does not have them.
    pub fn lines(&self) -> Vec<Line> {
        let line = |label, value| Line { label, value };
        let mut lines = vec![line("Kind", Some(self.format.clone()))];
        let shown = size((self.width, self.height));
        let pixels = f64::from(self.width) * f64::from(self.height) / 1e6;
        match self.origin {
            Origin::Image => {
                let megapixels = match pixels {
                    ..0.95 => shown,
                    _ => format!("{shown} · {pixels:.1} MP"),
                };
                lines.push(line("Size", Some(megapixels)));
            }
            Origin::Embedded { raw } => {
                lines.push(line("RAW image", raw.map(size)));
                let limit =
                    format!("{shown}, a JPEG embedded in the file. The RAW is not developed.");
                lines.push(line("Shown at most", Some(limit)));
            }
            Origin::Frame => lines.push(line("Size", Some(shown))),
        }
        if let Some(video) = &self.video {
            lines.push(line("Length", video.duration.map(clock)));
            let rate = video.frame_rate.and_then(measured);
            lines.push(line(
                "Frames",
                rate.map(|rate| format!("{} per second", hundredths(rate))),
            ));
            let range = if video.is_hdr {
                ", HDR shown as SDR"
            } else {
                ""
            };
            lines.push(line("Codec", Some(format!("{}{range}", video.codec))));
            return lines;
        }
        let shot = &self.shot;
        lines.extend([
            line("Taken", shot.time()),
            line("Camera", shot.camera()),
            line("Lens", shot.lens.clone()),
            line("Exposure", shot.settings()),
            line("Focal length", shot.focal()),
            line("Orientation", shot.turned().map(str::to_owned)),
            line("Color", self.profile.clone()),
        ]);
        if shot.has_location {
            lines.push(line("Location", Some("In the file, not shown here".into())));
        }
        lines
    }
}

fn hundredths(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Minutes and seconds, with hours if there are any.
pub fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    match hours {
        0 => format!("{minutes}:{:02}", seconds % 60),
        _ => format!("{hours}:{minutes:02}:{:02}", seconds % 60),
    }
}

/// How the user turned what an object shows, if at all.
pub fn describe_turn(turn: Turn) -> Option<&'static str> {
    match turn {
        Turn::None => None,
        Turn::Right => Some("Turned 90° right"),
        Turn::Half => Some("Turned 180°"),
        Turn::Left => Some("Turned 90° left"),
    }
}

/// A file size the way that the Finder counts, in powers of a thousand.
pub fn bytes(count: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let (mut value, mut unit) = (count as f64, 0);
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    match unit {
        0 if count == 1 => "1 byte".into(),
        2.. if value < 99.95 => format!("{} {}", decimal(value), UNITS[unit]),
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Field = (u16, u16, u32, Vec<u8>);

    fn text(tag: u16, text: &str) -> Field {
        let bytes = [text.as_bytes(), b"\0"].concat();
        (tag, 2, bytes.len() as u32, bytes)
    }

    /// EXIF with these fields in its three directories. `flip` gives big-endian.
    fn exif(main: &[Field], camera: &[Field], place: &[Field], big_endian: bool) -> Vec<u8> {
        let u16 = |value: u16| match big_endian {
            true => value.to_be_bytes(),
            false => value.to_le_bytes(),
        };
        let u32 = |value: u32| match big_endian {
            true => value.to_be_bytes(),
            false => value.to_le_bytes(),
        };
        let mut file = match big_endian {
            true => b"MM\0*".to_vec(),
            false => b"II*\0".to_vec(),
        };
        file.extend(u32(8));
        let length = |fields: usize| 2 + 12 * fields as u32 + 4;
        let camera_at = 8 + length(main.len() + 2);
        let place_at = camera_at + length(camera.len());
        let mut values_at = place_at + length(place.len());
        let pointers = [
            (0x8769, 4, 1, u32(camera_at).to_vec()),
            (0x8825, 4, 1, u32(place_at).to_vec()),
        ];
        let mut values: Vec<u8> = Vec::new();
        for fields in [&[main, &pointers].concat()[..], camera, place] {
            file.extend(u16(fields.len() as u16));
            for (tag, kind, count, bytes) in fields {
                file.extend([u16(*tag), u16(*kind)].concat());
                file.extend(u32(*count));
                if bytes.len() <= 4 {
                    file.extend(bytes);
                    file.extend(vec![0; 4 - bytes.len()]);
                } else {
                    file.extend(u32(values_at));
                    values_at += bytes.len() as u32;
                    values.extend(bytes);
                }
            }
            file.extend(u32(0));
        }
        file.extend(values);
        file
    }

    fn photo(big_endian: bool) -> Vec<u8> {
        let u16 = |value: u16| match big_endian {
            true => value.to_be_bytes().to_vec(),
            false => value.to_le_bytes().to_vec(),
        };
        let ratio = |a: u32, b: u32| match big_endian {
            true => [a.to_be_bytes(), b.to_be_bytes()].concat(),
            false => [a.to_le_bytes(), b.to_le_bytes()].concat(),
        };
        exif(
            &[
                text(0x10f, "SONY"),
                text(0x110, "ILCE-7C"),
                (0x112, 3, 1, u16(6)),
            ],
            &[
                (0x829a, 5, 1, ratio(1, 250)),
                (0x829d, 5, 1, ratio(28, 10)),
                (0x8827, 3, 1, u16(6400)),
                text(0x9003, "2026:12:18 17:03:22"),
                text(0x9011, "-08:00"),
                (0x920a, 5, 1, ratio(355, 10)),
                (0xa405, 3, 1, u16(53)),
                text(0xa434, "FE 28-60mm F4-5.6"),
            ],
            &[(2, 5, 3, vec![0; 24])],
            big_endian,
        )
    }

    #[test]
    fn the_notes_of_a_camera_are_read_in_either_byte_order() {
        for big_endian in [false, true] {
            let shot = Shot::parse(&photo(big_endian));
            assert_eq!(shot.camera().unwrap(), "SONY ILCE-7C");
            assert_eq!(shot.lens.as_deref(), Some("FE 28-60mm F4-5.6"));
            assert_eq!(shot.settings().unwrap(), "1/250 s · ƒ/2.8 · ISO 6400");
            assert_eq!(shot.focal().unwrap(), "35.5 mm (53 mm equivalent)");
            assert_eq!(shot.time().unwrap(), "2026-12-18 17:03:22 (-08:00)");
            assert_eq!(shot.turned(), Some("Turned 90° right"));
            assert!(shot.has_location);
        }
    }

    #[test]
    fn what_is_missing_stays_out_and_what_is_odd_is_not_repeated() {
        assert_eq!(Shot::parse(b""), Shot::default());
        assert_eq!(Shot::parse(b"II*\0\x08\0\0\0"), Shot::default());
        let zero = vec![0; 8];
        let odd = exif(
            &[
                text(0x10f, "Canon"),
                text(0x110, "Canon EOS R5"),
                (0x112, 3, 1, vec![9, 0]),
            ],
            &[
                (0x829a, 5, 1, zero.clone()),
                (0x829d, 5, 1, zero),
                (0x8827, 3, 1, vec![255, 255]),
                (0x8832, 4, 1, 102_400_u32.to_le_bytes().to_vec()),
                text(0x9003, "0000:00:00 00:00:00"),
                text(0xa434, "\u{1b}[31mred\nlens"),
            ],
            &[(0, 1, 4, vec![2, 3, 0, 0])],
            false,
        );
        let shot = Shot::parse(&odd);
        assert_eq!(shot.camera().unwrap(), "Canon EOS R5");
        assert_eq!(shot.settings().unwrap(), "ISO 102400");
        assert_eq!(
            (shot.time(), shot.turned(), shot.focal()),
            (None, None, None)
        );
        assert_eq!(shot.lens.as_deref(), Some("[31mred lens"));
        assert!(!shot.has_location, "only a version");
        let slow = Shot {
            exposure: Some(0.3),
            ..Shot::default()
        };
        assert_eq!(slow.settings().unwrap(), "0.3 s");
    }

    #[test]
    fn damage_anywhere_never_panics() {
        for original in [photo(false), photo(true)] {
            for end in 0..original.len() {
                Shot::parse(&original[..end]);
            }
            for at in 0..original.len() {
                for value in [0, 1, 0x7f, 0xff] {
                    let mut bytes = original.clone();
                    bytes[at] = value;
                    let shot = Shot::parse(&bytes);
                    let lens = shot.lens.as_deref().unwrap_or_default();
                    assert!(lens.chars().count() <= MAX_TEXT);
                    let _ = (shot.camera(), shot.settings(), shot.focal(), shot.time());
                }
            }
        }
    }

    #[test]
    fn exif_is_found_in_a_jpeg_before_its_pixels() {
        let segment = |marker: u8, body: &[u8]| {
            let length = (body.len() as u16 + 2).to_be_bytes();
            [&[0xff, marker], &length[..], body].concat()
        };
        let exif = segment(0xe1, b"Exif\0\0II*\0");
        let start = b"\xff\xd8".to_vec();
        let xmp = segment(0xe1, b"http://ns.adobe.com/");
        let jpeg = [
            &start[..],
            &segment(0xe0, b"JFIF\0"),
            &xmp,
            b"\xff\xff",
            &exif,
        ]
        .concat();
        assert_eq!(exif_in_jpeg(&jpeg), Some(&b"II*\0"[..]));
        for end in 0..jpeg.len() {
            assert_eq!(exif_in_jpeg(&jpeg[..end]), None);
        }
        let late = [&start[..], &segment(0xda, b""), &exif].concat();
        assert_eq!(exif_in_jpeg(&late), None);
        let short = [&start[..], &[0xff, 0xe0, 0, 0], &exif].concat();
        assert_eq!(exif_in_jpeg(&short), None);
    }

    #[test]
    fn profiles_of_both_versions_have_a_name() {
        let profile = |tag: &[u8]| {
            let mut bytes = vec![0; 128];
            bytes.extend(1_u32.to_be_bytes());
            bytes.extend(b"desc");
            bytes.extend(144_u32.to_be_bytes());
            bytes.extend((tag.len() as u32).to_be_bytes());
            bytes.extend(tag);
            bytes
        };
        let old = [b"desc\0\0\0\0\0\0\0\x05", &b"sRGB\0"[..]].concat();
        assert_eq!(profile_name(&profile(&old)).unwrap(), "sRGB");
        let name: Vec<u8> = "Display P3"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut new = b"mluc\0\0\0\0\0\0\0\x01\0\0\0\x0cenUS\0\0\0\x14\0\0\0\x1c".to_vec();
        new.extend(name);
        let new = profile(&new);
        assert_eq!(profile_name(&new).unwrap(), "Display P3");
        for end in 0..new.len() {
            assert_eq!(profile_name(&new[..end]), None);
        }
        for at in 128..new.len() {
            let mut bytes = new.clone();
            bytes[at] = 0xff;
            profile_name(&bytes);
        }
    }

    #[test]
    fn a_raw_file_says_that_its_preview_is_the_limit() {
        let mut details = Details {
            fingerprint: Fingerprint {
                volume: 0,
                file: 0,
                size: 0,
                modified_ns: 0,
                changed_ns: 0,
            },
            format: "RAW".into(),
            width: 1616,
            height: 1080,
            origin: Origin::Embedded {
                raw: Some((6048, 4024)),
            },
            profile: None,
            shot: Shot::default(),
            video: None,
        };
        let find = |details: &Details, label| {
            let mut lines = details.lines().into_iter();
            lines
                .find(|line| line.label == label)
                .map(|line| line.value)
        };
        assert_eq!(
            find(&details, "RAW image"),
            Some(Some("6048 × 4024".into()))
        );
        let limit = find(&details, "Shown at most").flatten().unwrap();
        assert!(limit.starts_with("1616 × 1080, a JPEG embedded"), "{limit}");
        assert_eq!(find(&details, "Camera"), Some(None), "listed as missing");
        assert_eq!(find(&details, "Location"), None);

        details.origin = Origin::Frame;
        details.video = Some(Video {
            codec: "HEVC".into(),
            duration: Some(Duration::from_secs(3723)),
            frame_rate: Some(29.97),
            is_hdr: true,
        });
        assert_eq!(find(&details, "Length").flatten().unwrap(), "1:02:03");
        assert_eq!(
            find(&details, "Frames").flatten().unwrap(),
            "29.97 per second"
        );
        assert_eq!(
            find(&details, "Codec").flatten().unwrap(),
            "HEVC, HDR shown as SDR"
        );
    }

    #[test]
    fn sizes_are_counted_like_the_finder_does() {
        let sizes = [0, 1, 999, 1_000, 24_345_678, 999_999, 2_100_000_000].map(bytes);
        let expected = [
            "0 bytes",
            "1 byte",
            "999 bytes",
            "1 KB",
            "24.3 MB",
            "1 MB",
            "2.1 GB",
        ];
        assert_eq!(sizes, expected);
    }
}
