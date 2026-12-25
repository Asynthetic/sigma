//! One VideoToolbox decompression session.

use std::{
    ffi::c_void,
    mem,
    ptr::{self, NonNull},
    sync::{Mutex, PoisonError},
};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::{CMFormatDescription, CMTime};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use objc2_video_toolbox::*;

use crate::{MediaError, movie::nanoseconds, source::Sample};

/// A decoded frame. Its surface belongs to the decoder's pool and returns there
/// when the last reference is dropped.
pub struct Frame {
    pub pts_ns: i64,
    pub buffer: CFRetained<CVPixelBuffer>,
}

// SAFETY: CoreVideo buffers may be retained, released and read on any thread. The
// decoder does not write to a buffer that is still referenced.
unsafe impl Send for Frame {}

#[derive(Default)]
struct Output {
    frames: Vec<Frame>,
    error: Option<i32>,
}

pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    // The callback holds a pointer to it, so it stays in place.
    output: Box<Mutex<Output>>,
}

impl Decoder {
    /// Frames keep the layout that the decoder produces: 4:2:0 in two planes, with
    /// 8 or 10 bits, in the range of the source.
    pub fn new(format: &CMFormatDescription, full_range: bool) -> Result<Self, MediaError> {
        let output = Box::<Mutex<Output>>::default();
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(decoded),
            decompressionOutputRefCon: (&raw const *output).cast_mut().cast(),
        };
        let mut formats = [
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        ];
        if full_range {
            formats.rotate_left(2);
        }
        let formats = formats.map(|format| CFNumber::new_i64(format.into()));
        let formats = CFArray::from_retained_objects(&formats);
        let surface = CFDictionary::<CFString, CFType>::empty();
        let mut session = ptr::null_mut();
        // SAFETY: the attributes have the documented types. `output` outlives the
        // session, which `drop` drains and invalidates first.
        let status = unsafe {
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ],
                &[formats.as_ref(), surface.as_ref(), CFBoolean::new(true)],
            );
            VTDecompressionSession::create(
                None,
                format,
                None,
                Some(attributes.as_opaque()),
                &callback,
                NonNull::from(&mut session),
            )
        };
        let session = NonNull::new(session).filter(|_| status == 0).ok_or(
            match status == kVTVideoDecoderBadDataErr {
                true => MediaError::Corrupt,
                false => MediaError::Unsupported,
            },
        )?;
        Ok(Self {
            // SAFETY: a successful call hands over one reference.
            session: unsafe { CFRetained::from_raw(session) },
            output,
        })
    }

    /// Queues a sample. With `skip`, it is decoded for the frames that refer to it
    /// but no picture comes out.
    pub fn decode(&self, sample: &Sample, skip: bool) -> Result<(), MediaError> {
        let mut flags = VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression;
        if skip {
            flags |= VTDecodeFrameFlags::Frame_DoNotOutputFrame;
        }
        // SAFETY: the sample is complete, and no per-frame context is passed.
        let status = unsafe {
            self.session
                .decode_frame(&sample.buffer, flags, ptr::null_mut(), ptr::null_mut())
        };
        match status {
            0 => Ok(()),
            _ => Err(failure(status)),
        }
    }

    /// Waits until every queued sample is decoded.
    pub fn wait(&self) -> Result<(), MediaError> {
        // SAFETY: the session is valid.
        unsafe {
            self.session.finish_delayed_frames();
            self.session.wait_for_asynchronous_frames();
        }
        match self.lock().error.take() {
            Some(status) => Err(failure(status)),
            None => Ok(()),
        }
    }

    /// The frames that are finished, in decoding order.
    pub fn take(&self) -> Vec<Frame> {
        mem::take(&mut self.lock().frames)
    }

    /// Whether the media engine decodes this stream, and whether its surfaces are
    /// handed out without a conversion inside VideoToolbox.
    pub fn evidence(&self) -> (bool, bool) {
        // SAFETY: both keys are immutable strings exported by VideoToolbox.
        unsafe {
            (
                self.flag(kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder),
                self.flag(kVTDecompressionPropertyKey_PixelBufferPoolIsShared),
            )
        }
    }

    fn flag(&self, key: &CFString) -> bool {
        let mut value: *mut CFType = ptr::null_mut();
        // SAFETY: the value is a CFType that the call hands over.
        unsafe {
            VTSessionCopyProperty(self.session.as_ref(), key, None, (&raw mut value).cast());
            NonNull::new(value)
                .map(|value| CFRetained::from_raw(value))
                .and_then(|value| Some(value.downcast_ref::<CFBoolean>()?.as_bool()))
                .unwrap_or(false)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Output> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: no callback runs after the wait, so `output` can go.
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

fn failure(status: i32) -> MediaError {
    let missing = [
        kVTCouldNotFindVideoDecoderErr,
        kVTVideoDecoderUnsupportedDataFormatErr,
    ];
    match missing.contains(&status) {
        true => MediaError::Unsupported,
        false => MediaError::Corrupt,
    }
}

/// Called on a thread of VideoToolbox, once for each sample.
unsafe extern "C-unwind" fn decoded(
    output: *mut c_void,
    _: *mut c_void,
    status: i32,
    _: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    pts: CMTime,
    _: CMTime,
) {
    // SAFETY: `Decoder` keeps the output alive until callbacks have ended.
    let output = unsafe { &*output.cast::<Mutex<Output>>() };
    let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
    if status != 0 {
        output.error.get_or_insert(status);
    } else if let (Some(image), Some(pts_ns)) = (NonNull::new(image), nanoseconds(pts)) {
        // SAFETY: the image is valid during the call and retained beyond it.
        let buffer = unsafe { CFRetained::retain(image) };
        output.frames.push(Frame { pts_ns, buffer });
    }
}
