//! One way to read compressed frames from both kinds of container.

use std::{
    ffi::c_void,
    fs::File,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
    ptr::{self, NonNull},
    time::Duration,
};

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CGSize,
};
use objc2_core_media::*;
use objc2_core_video::{
    CVColorPrimariesGetIntegerCodePointForString, CVTransferFunctionGetIntegerCodePointForString,
    CVYCbCrMatrixGetIntegerCodePointForString,
};

use crate::{
    Codec, Color, Container, Fingerprint, MAX_FRAME_PIXELS, Matrix, MediaError, Primaries, Probe,
    Transfer, container,
    matroska::{self, Matroska},
    movie::Movie,
};

/// Something that can interrupt a longer read.
pub type Stop<'a> = &'a dyn Fn() -> bool;

/// A compressed frame, ready for the decoder.
pub struct Sample {
    pub buffer: CFRetained<CMSampleBuffer>,
    pub pts_ns: i64,
    /// Decoding can start here.
    #[cfg_attr(not(test), expect(dead_code, reason = "readers seek to keyframes"))]
    pub key: bool,
}

pub struct Source {
    reader: Reader,
    pub format: CFRetained<CMFormatDescription>,
    pub color: Color,
    codec: Codec,
    display: (u32, u32),
    coded: (u32, u32),
    pub rotation: u16,
    pub duration: Option<Duration>,
    end_ns: Option<i64>,
    pub frame_rate: Option<f64>,
}

enum Reader {
    Movie(Movie),
    Matroska(Box<Matroska<Input>>),
}

struct Input {
    file: File,
    size: u64,
}

impl matroska::Input for Input {
    fn len(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.file.read_at(buffer, offset)
    }
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        let source = match container(path).ok_or(MediaError::Unsupported)? {
            Container::Movie => {
                let movie = Movie::open(path)?;
                let format = movie.format.clone();
                Self {
                    color: color(&format, [2; 3]),
                    codec: codec(&format),
                    display: movie.display,
                    coded: dimensions(&format)?,
                    rotation: movie.rotation,
                    duration: movie.duration,
                    end_ns: movie.end_ns,
                    frame_rate: movie.frame_rate,
                    format,
                    reader: Reader::Movie(movie),
                }
            }
            Container::Matroska => {
                let unavailable = |error: std::io::Error| MediaError::Unavailable(error.kind());
                let file = File::options()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(path)
                    .map_err(unavailable)?;
                let size = file.metadata().map_err(unavailable)?.len();
                let reader = Matroska::open(Input { file, size })?;
                let track = &reader.track;
                let format = describe(track)?;
                let coded = dimensions(&format)?;
                let square = presentation(&format);
                // Square pixels in the video itself come before the container,
                // whose display size may be an aspect ratio.
                let display = match track.display {
                    (0, 0) => square,
                    size => fill(coded, size),
                };
                Self {
                    color: color(&format, track.color),
                    codec: codec(&format),
                    display: turned(display, track.rotation),
                    coded,
                    rotation: track.rotation,
                    duration: reader.duration_ns.map(Duration::from_nanos),
                    end_ns: None,
                    frame_rate: track.frame_ns.map(|ns| 1e9 / ns as f64),
                    format,
                    reader: Reader::Matroska(Box::new(reader)),
                }
            }
        };
        match source.display {
            (0, _) | (_, 0) => Err(MediaError::Corrupt),
            _ => Ok(source),
        }
    }

    pub fn probe(&self, fingerprint: Fingerprint) -> Probe {
        Probe {
            width: self.display.0,
            height: self.display.1,
            coded_width: self.coded.0,
            coded_height: self.coded.1,
            rotation: self.rotation,
            container: match self.reader {
                Reader::Movie(_) => Container::Movie,
                Reader::Matroska(_) => Container::Matroska,
            },
            codec: self.codec,
            color: self.color,
            duration: self.duration,
            frame_rate: self.frame_rate,
            fingerprint,
        }
    }

    /// Makes [`next`](Self::next) continue with the last keyframe at or before
    /// `pts_ns`, or with the first one.
    pub fn seek(&mut self, pts_ns: i64, stop: Stop) -> Result<(), MediaError> {
        match &mut self.reader {
            Reader::Movie(movie) => movie.seek(pts_ns, stop),
            Reader::Matroska(reader) => reader.seek(pts_ns, stop),
        }
    }

    /// The next sample in decoding order, or `None` at the end.
    pub fn next(&mut self, stop: Stop) -> Result<Option<Sample>, MediaError> {
        match &mut self.reader {
            Reader::Movie(movie) => movie.next(),
            Reader::Matroska(reader) => match reader.next_packet(stop)? {
                Some(packet) => wrap(&packet, &self.format).map(Some),
                None => Ok(None),
            },
        }
    }

    /// Whether a frame is shown at all, or only there for others to refer to.
    pub fn shows(&self, pts_ns: i64) -> bool {
        pts_ns >= 0 && self.end_ns.is_none_or(|end| pts_ns < end)
    }

    /// Bytes read so far, known only for our own reader.
    pub fn read_bytes(&self) -> Option<u64> {
        match &self.reader {
            Reader::Movie(_) => None,
            Reader::Matroska(reader) => Some(reader.read_bytes()),
        }
    }
}

pub fn turned(size: (u32, u32), rotation: u16) -> (u32, u32) {
    match rotation {
        90 | 270 => (size.1, size.0),
        _ => size,
    }
}

/// The size with the aspect ratio of `shape` that keeps the coded height and,
/// as CoreMedia does, stretches the width.
fn fill(coded: (u32, u32), shape: (u32, u32)) -> (u32, u32) {
    let width = f64::from(coded.1) * f64::from(shape.0) / f64::from(shape.1);
    // An absurd ratio is a mistake in the file.
    match width / f64::from(coded.0) {
        0.2..=5.0 => (width.round() as u32, coded.1),
        _ => coded,
    }
}

fn dimensions(format: &CMFormatDescription) -> Result<(u32, u32), MediaError> {
    // SAFETY: the description is of a video track.
    let size = unsafe { CMVideoFormatDescriptionGetDimensions(format) };
    match (u32::try_from(size.width), u32::try_from(size.height)) {
        (Ok(width @ 1..), Ok(height @ 1..)) => {
            match u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS {
                true => Err(MediaError::TooLarge),
                false => Ok((width, height)),
            }
        }
        _ => Err(MediaError::Corrupt),
    }
}

fn presentation(format: &CMFormatDescription) -> (u32, u32) {
    // SAFETY: the description is of a video track.
    let CGSize { width, height } =
        unsafe { CMVideoFormatDescriptionGetPresentationDimensions(format, true, true) };
    (width.round() as u32, height.round() as u32)
}

/// Lets CoreMedia read the parameter sets, which also yields the pixel shape and
/// the colors that the video itself declares.
fn describe(track: &matroska::Track) -> Result<CFRetained<CMFormatDescription>, MediaError> {
    let mut format = ptr::null();
    let status = if track.codec == matroska::Codec::Av1 {
        if u64::from(track.width) * u64::from(track.height) > MAX_FRAME_PIXELS {
            return Err(MediaError::TooLarge);
        }
        let atoms = CFDictionary::<CFString, CFData>::from_slices(
            &[&*CFString::from_static_str("av1C")],
            &[&*CFData::from_bytes(&track.private)],
        );
        // SAFETY: the extension has the documented type, and the output pointer
        // is writable.
        unsafe {
            let extensions = CFDictionary::<CFString, CFDictionary<CFString, CFData>>::from_slices(
                &[kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms],
                &[&*atoms],
            );
            CMVideoFormatDescriptionCreate(
                None,
                kCMVideoCodecType_AV1,
                track.width as i32,
                track.height as i32,
                Some(extensions.as_opaque()),
                NonNull::from(&mut format),
            )
        }
    } else {
        let (sets, length) =
            matroska::parameter_sets(track.codec, &track.private).ok_or(MediaError::Corrupt)?;
        let mut pointers: Vec<NonNull<u8>> =
            sets.iter().map(|set| NonNull::from(&set[0])).collect();
        let mut sizes: Vec<usize> = sets.iter().map(|set| set.len()).collect();
        let pointers = NonNull::from(pointers.as_mut_slice()).cast();
        let sizes = NonNull::from(sizes.as_mut_slice()).cast();
        let out = NonNull::from(&mut format);
        // SAFETY: both arrays have `sets.len()` entries that describe live
        // slices, and CoreMedia copies them.
        unsafe {
            match track.codec {
                matroska::Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    pointers,
                    sizes,
                    length,
                    out,
                ),
                _ => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    sets.len(),
                    pointers,
                    sizes,
                    length,
                    None,
                    out,
                ),
            }
        }
    };
    match NonNull::new(format.cast_mut()) {
        // SAFETY: a successful call hands over one reference.
        Some(format) if status == 0 => Ok(unsafe { CFRetained::from_raw(format) }),
        _ => Err(MediaError::Corrupt),
    }
}

/// Copies a packet into a sample buffer.
fn wrap(packet: &matroska::Packet, format: &CMFormatDescription) -> Result<Sample, MediaError> {
    let size = packet.data.len();
    let source = packet.data.first().ok_or(MediaError::Corrupt)?;
    let (mut block, mut buffer) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: CoreMedia allocates `size` bytes, which are then filled from as
    // many bytes of the packet. Each output pointer is writable, and a
    // successful call hands over one reference.
    unsafe {
        let status = CMBlockBuffer::create_with_memory_block(
            None,
            ptr::null_mut(),
            size,
            None,
            ptr::null(),
            0,
            size,
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        );
        let block = NonNull::new(block)
            .filter(|_| status == 0)
            .map(|block| CFRetained::from_raw(block))
            .ok_or(MediaError::Corrupt)?;
        let bytes = NonNull::from(source).cast::<c_void>();
        if CMBlockBuffer::replace_data_bytes(bytes, &block, 0, size) != 0 {
            return Err(MediaError::Corrupt);
        }
        let timing = CMSampleTimingInfo {
            duration: kCMTimeInvalid,
            presentationTimeStamp: CMTime::new(packet.pts_ns, 1_000_000_000),
            decodeTimeStamp: kCMTimeInvalid,
        };
        let status = CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(format),
            1,
            1,
            &timing,
            1,
            &size,
            NonNull::from(&mut buffer),
        );
        let buffer = NonNull::new(buffer)
            .filter(|_| status == 0)
            .map(|buffer| CFRetained::from_raw(buffer))
            .ok_or(MediaError::Corrupt)?;
        Ok(Sample {
            buffer,
            pts_ns: packet.pts_ns,
            key: packet.key,
        })
    }
}

fn codec(format: &CMFormatDescription) -> Codec {
    // SAFETY: the description is valid.
    let code = unsafe { format.media_sub_type() };
    match &code.to_be_bytes() {
        b"avc1" | b"avc3" => Codec::H264,
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Codec::Hevc,
        b"av01" => Codec::Av1,
        [b'a', b'p', ..] => Codec::ProRes,
        _ => Codec::Other(code),
    }
}

/// Reads the colors from the description, and those it lacks from the container's
/// code points.
fn color(format: &CMFormatDescription, container: [u64; 3]) -> Color {
    // SAFETY: the keys are immutable strings exported by CoreMedia.
    let (extension, keys, range) = unsafe {
        (
            |key: &CFString| format.extension(key),
            [
                kCMFormatDescriptionExtension_ColorPrimaries,
                kCMFormatDescriptionExtension_TransferFunction,
                kCMFormatDescriptionExtension_YCbCrMatrix,
            ],
            kCMFormatDescriptionExtension_FullRangeVideo,
        )
    };
    let code = |index: usize, convert: fn(&CFString) -> i32| {
        extension(keys[index])
            .and_then(|value| Some(convert(value.downcast_ref::<CFString>()?)))
            .unwrap_or_else(|| container[index].try_into().unwrap_or(2))
    };
    Color {
        primaries: match code(0, |name| {
            CVColorPrimariesGetIntegerCodePointForString(Some(name))
        }) {
            1 => Primaries::Bt709,
            2 => Primaries::Unspecified,
            5 | 6 => Primaries::Bt601,
            9 => Primaries::Bt2020,
            12 => Primaries::DisplayP3,
            _ => Primaries::Other,
        },
        transfer: match code(1, |name| {
            CVTransferFunctionGetIntegerCodePointForString(Some(name))
        }) {
            1 | 6 | 14 | 15 => Transfer::Bt709,
            2 => Transfer::Unspecified,
            13 => Transfer::Srgb,
            16 => Transfer::Pq,
            18 => Transfer::Hlg,
            _ => Transfer::Other,
        },
        matrix: match code(2, |name| {
            CVYCbCrMatrixGetIntegerCodePointForString(Some(name))
        }) {
            1 => Matrix::Bt709,
            2 => Matrix::Unspecified,
            5 | 6 => Matrix::Bt601,
            9 => Matrix::Bt2020,
            _ => Matrix::Other,
        },
        full_range: extension(range).is_some_and(|value| match value.downcast_ref::<CFBoolean>() {
            Some(value) => value.as_bool(),
            None => value
                .downcast_ref::<CFNumber>()
                .and_then(|value| value.as_i64())
                .is_some_and(|value| value != 0),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str) -> Source {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
        Source::open(format!("{folder}{name}").as_ref()).unwrap()
    }

    /// Time in milliseconds and whether it is a keyframe, in decoding order.
    fn samples(source: &mut Source) -> Vec<(i64, bool)> {
        std::iter::from_fn(|| source.next(&|| false).unwrap())
            .map(|sample| ((sample.pts_ns + 500_000) / 1_000_000, sample.key))
            .collect()
    }

    #[test]
    fn both_containers_give_the_same_samples_at_the_same_times() {
        let expected = samples(&mut open("h264.mkv"));
        assert_eq!(expected.len(), 48);
        let mut times: Vec<i64> = expected.iter().map(|sample| sample.0).collect();
        assert!(!times.is_sorted(), "the fixture has frames out of order");
        times.sort();
        assert_eq!(times[..3], [0, 42, 83]);
        for name in ["h264.mp4", "h264.mov"] {
            assert_eq!(samples(&mut open(name)), expected, "{name}");
        }
    }

    #[test]
    fn both_containers_seek_to_the_keyframe_before() {
        for name in ["h264.mkv", "live.mkv", "h264.mp4", "h264.mov"] {
            let mut source = open(name);
            for (target, expected) in [(1_990, 1_500), (499, 0), (500, 500), (0, 0), (9_000, 1_500)]
            {
                source.seek(target * 1_000_000, &|| false).unwrap();
                let first = samples(&mut source)[0];
                assert_eq!(first, (expected, true), "{name} {target}");
            }
        }
    }
}
