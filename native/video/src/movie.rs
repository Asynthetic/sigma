//! Reads the video track of MP4 and QuickTime files with AVFoundation. Its
//! sample cursors walk the index and read one compressed frame at a time.

use std::{path::Path, time::Duration};

use objc2::{AnyThread, rc::Retained, runtime::AnyObject};
use objc2_av_foundation::{
    AVAssetReferenceRestrictions, AVAssetTrack, AVMediaTypeVideo, AVSampleBufferGenerator,
    AVSampleBufferRequest, AVSampleCursor, AVURLAsset, AVURLAssetReferenceRestrictionsKey,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMFormatDescription, CMTime, CMTimeFlags};
use objc2_foundation::{NSCopying, NSDictionary, NSNumber, NSURL};

use crate::{
    MediaError,
    source::{Sample, Stop},
};

/// Samples passed on the way back to a keyframe. Encoders place one at least
/// every few seconds; a screen recording can have a single one.
const MAX_STEPS: usize = 100_000;

pub struct Movie {
    pub format: CFRetained<CMFormatDescription>,
    /// Before rotation, with square pixels, as the file claims.
    pub natural: (u32, u32),
    pub rotation: u16,
    pub duration: Option<Duration>,
    pub frame_rate: Option<f64>,
    /// Where the edit starts and ends. Frames from the end on are cut off.
    pub start_ns: i64,
    pub end_ns: Option<i64>,
    /// The time of the frame that is visible at the start, which can be earlier.
    pub first_ns: i64,
    /// Added to the time of a sample to get the time at which it is shown.
    offset_ns: i64,
    track: Retained<AVAssetTrack>,
    generator: Retained<AVSampleBufferGenerator>,
    cursor: Option<Retained<AVSampleCursor>>,
    // The track refers to its asset weakly.
    _asset: Retained<AVURLAsset>,
}

impl Movie {
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        let url = NSURL::from_file_path(path).ok_or(MediaError::Unsupported)?;
        // SAFETY: the option has the documented type. The synchronous getters are
        // discouraged on the main thread only.
        unsafe {
            // A movie can name other files or servers as the place of its media.
            let restrictions = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.0);
            let restrictions: &AnyObject = &restrictions;
            let options =
                NSDictionary::from_slices(&[AVURLAssetReferenceRestrictionsKey], &[restrictions]);
            let asset = AVURLAsset::initWithURL_options(AVURLAsset::alloc(), &url, Some(&options));
            let video = AVMediaTypeVideo.ok_or(MediaError::Unsupported)?;
            #[expect(deprecated, reason = "its replacement is asynchronous")]
            let tracks = asset.tracksWithMediaType(video);
            let others = || !asset.tracks().is_empty();
            // A file with only sound is fine. Without any track it is damaged.
            let track = tracks.firstObject().ok_or_else(|| match others() {
                true => MediaError::Unsupported,
                false => MediaError::Corrupt,
            })?;
            if asset.hasProtectedContent() || !track.canProvideSampleCursors() {
                return Err(MediaError::Unsupported);
            }
            let format = track
                .formatDescriptions()
                .firstObject()
                .ok_or(MediaError::Corrupt)?;
            // SAFETY: AVFoundation documents the elements as format descriptions.
            let format: CFRetained<CMFormatDescription> =
                Retained::cast_unchecked::<CMFormatDescription>(format).into();
            let size = track.naturalSize();
            let transform = track.preferredTransform();
            let side = |value: f64| value.round().clamp(0.0, f64::from(u32::MAX)) as u32;
            let rotation = rotation(transform.a, transform.b);
            let generator = AVSampleBufferGenerator::initWithAsset_timebase(
                AVSampleBufferGenerator::alloc(),
                &asset,
                None,
            );
            let duration = track.timeRange().duration;
            let (offset_ns, start_ns, end_ns) = edit(&track);
            // The cursor is at the last frame up to that time, or at the first one.
            let time = CMTime::new(start_ns.saturating_sub(offset_ns), 1_000_000_000);
            let first_ns = track
                .makeSampleCursorWithPresentationTimeStamp(time)
                .and_then(|cursor| nanoseconds(cursor.presentationTimeStamp()))
                .map_or(start_ns, |ns| ns.saturating_add(offset_ns).min(start_ns));
            let rate = f64::from(track.nominalFrameRate());
            Ok(Self {
                format,
                natural: (side(size.width), side(size.height)),
                rotation,
                duration: nanoseconds(duration)
                    .and_then(|ns| u64::try_from(ns).ok())
                    .filter(|ns| *ns > 0)
                    .map(Duration::from_nanos),
                frame_rate: (rate.is_finite() && rate > 0.0).then_some(rate),
                start_ns,
                end_ns,
                first_ns,
                offset_ns,
                cursor: track.makeSampleCursorAtFirstSampleInDecodeOrder(),
                track,
                generator,
                _asset: asset,
            })
        }
    }

    pub fn seek(&mut self, pts_ns: i64, stop: Stop) -> Result<(), MediaError> {
        // SAFETY: cursors stay within their track, and a step tells how far it
        // went.
        unsafe {
            let pts_ns = pts_ns.saturating_sub(self.offset_ns);
            let time = CMTime::new(pts_ns, 1_000_000_000);
            self.cursor = self.track.makeSampleCursorWithPresentationTimeStamp(time);
            let Some(cursor) = &self.cursor else {
                return Err(MediaError::Corrupt);
            };
            for _ in 0..MAX_STEPS {
                let at = nanoseconds(cursor.presentationTimeStamp());
                if is_key(cursor) && at.is_none_or(|at| at <= pts_ns) {
                    return Ok(());
                }
                if stop() {
                    return Err(MediaError::Cancelled);
                }
                if cursor.stepInDecodeOrderByCount(-1) != -1 {
                    // The first sample, which has to serve whatever it is.
                    return Ok(());
                }
            }
        }
        Err(MediaError::Corrupt)
    }

    pub fn next(&mut self) -> Result<Option<Sample>, MediaError> {
        let Some(cursor) = &self.cursor else {
            return Ok(None);
        };
        // SAFETY: the request copies nothing but its settings, so it gets a cursor
        // of its own.
        unsafe {
            let request = AVSampleBufferRequest::initWithStartCursor(
                AVSampleBufferRequest::alloc(),
                &cursor.copy(),
            );
            request.setMaxSampleCount(1);
            let buffer = self
                .generator
                .createSampleBufferForRequest_error(&request)
                .map_err(|_| MediaError::Corrupt)?;
            let sample = Sample {
                buffer: buffer.into(),
                pts_ns: nanoseconds(cursor.presentationTimeStamp())
                    .and_then(|pts_ns| pts_ns.checked_add(self.offset_ns))
                    .ok_or(MediaError::Corrupt)?,
                key: is_key(cursor),
            };
            if cursor.stepInDecodeOrderByCount(1) != 1 {
                self.cursor = None;
            }
            Ok(Some(sample))
        }
    }
}

/// The shift from sample times to playback times, and the start and end of the
/// first edit.
///
/// Nearly every file has one: encoders that reorder frames start at a later time
/// and shift it back, and trimming a clip only moves its edges. Further edits,
/// as in a slow-motion clip, are not followed.
unsafe fn edit(track: &AVAssetTrack) -> (i64, i64, Option<i64>) {
    // SAFETY: the track is valid.
    unsafe {
        let segments = track.segments();
        let segment = segments
            .to_vec()
            .into_iter()
            .find(|segment| !segment.isEmpty());
        let Some(mapping) = segment.map(|segment| segment.timeMapping()) else {
            return (0, 0, None);
        };
        let (media, shown) = (nanoseconds(mapping.source.start), mapping.target);
        let start = nanoseconds(shown.start);
        let offset = start
            .zip(media)
            .and_then(|(start, media)| start.checked_sub(media));
        let end = start
            .zip(nanoseconds(shown.duration))
            .and_then(|(start, length)| start.checked_add(length));
        (offset.unwrap_or(0), start.unwrap_or(0), end)
    }
}

/// Open GOPs start with a partial sync sample, after which some frames that are
/// shown earlier cannot be decoded. Those come before the time that was asked for.
unsafe fn is_key(cursor: &AVSampleCursor) -> bool {
    // SAFETY: the cursor is valid.
    let sync = unsafe { cursor.currentSampleSyncInfo() };
    sync.sampleIsFullSync.as_bool() || sync.sampleIsPartialSync.as_bool()
}

/// The clockwise turn of a transform. Mirroring and other angles are ignored.
fn rotation(a: f64, b: f64) -> u16 {
    if !(a.is_finite() && b.is_finite()) || (a == 0.0 && b == 0.0) {
        return 0;
    }
    let quarters = (b.atan2(a) / std::f64::consts::FRAC_PI_2).round();
    (quarters.rem_euclid(4.0) * 90.0) as u16
}

pub fn nanoseconds(time: CMTime) -> Option<i64> {
    let (value, scale, flags) = (time.value, time.timescale, time.flags);
    let special = CMTimeFlags::PositiveInfinity | CMTimeFlags::NegativeInfinity;
    if !flags.contains(CMTimeFlags::Valid)
        || flags.intersects(special | CMTimeFlags::Indefinite)
        || scale <= 0
    {
        return None;
    }
    i64::try_from(i128::from(value) * 1_000_000_000 / i128::from(scale)).ok()
}
