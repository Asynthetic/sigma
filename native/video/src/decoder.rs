//! One VideoToolbox decompression session.

use std::{
    ffi::c_void,
    mem,
    ptr::{self, NonNull},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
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

use crate::{MediaError, source::Sample};

/// A decoded frame. Its surface belongs to the decoder's pool and returns there
/// when the last reference is dropped.
pub struct Frame {
    pub pts_ns: i64,
    pub buffer: CFRetained<CVPixelBuffer>,
}

// SAFETY: CoreVideo buffers may be retained, released and read on any thread. The
// decoder does not write to a buffer that is still referenced.
unsafe impl Send for Frame {}

/// Samples that VideoToolbox works on at once. More of them do not make the media
/// engine faster and each holds a surface.
pub const IN_FLIGHT: usize = 4;

/// Samples that could not be decoded.
#[derive(Clone, Copy, Default)]
pub struct Failures {
    /// Since they were last taken.
    pub count: u64,
    /// Without a success after them.
    pub in_a_row: u32,
}

#[derive(Default)]
struct State {
    frames: Vec<Frame>,
    error: Option<i32>,
    failures: Failures,
    /// Samples without a callback yet.
    pending: usize,
}

impl State {
    fn fail(&mut self) {
        self.failures.count += 1;
        self.failures.in_a_row += 1;
    }
}

#[derive(Default)]
struct Output {
    state: Mutex<State>,
    finished: Condvar,
}

/// The layout of decoded frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// What the decoder produces: 4:2:0 in two planes, with 8 or 10 bits, in the
    /// range of the source.
    Native,
    /// 8 bits in full range, the only layout that GPUI draws. The matrix stays that
    /// of the source, which GPUI does not know.
    FullRange,
}

pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    // The callback holds a pointer to it, so it stays in place.
    output: Box<Output>,
}

impl Decoder {
    pub fn new(
        format: &CMFormatDescription,
        full_range: bool,
        layout: Layout,
    ) -> Result<Self, MediaError> {
        let output = Box::<Output>::default();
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
        let formats = match layout {
            Layout::Native => &formats[..],
            Layout::FullRange => &[kCVPixelFormatType_420YpCbCr8BiPlanarFullRange],
        };
        let formats: Vec<_> = formats
            .iter()
            .map(|format| CFNumber::new_i64((*format).into()))
            .collect();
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

    /// Queues a sample, after waiting while [`IN_FLIGHT`] others are not finished. With `skip`, it is decoded for the frames that refer to it
    /// but no picture comes out.
    pub fn decode(&self, sample: &Sample, skip: bool) -> Result<(), MediaError> {
        let mut state = self.lock();
        while state.pending >= IN_FLIGHT {
            state = self
                .output
                .finished
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.pending += 1;
        drop(state);
        let mut flags = VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression;
        if skip {
            flags |= VTDecodeFrameFlags::Frame_DoNotOutputFrame;
        }
        // The time inside the sample does not know about edits.
        let context = ptr::without_provenance_mut(sample.pts_ns as usize);
        // SAFETY: the sample is complete, and the context is a number and no
        // pointer.
        let status = unsafe {
            self.session
                .decode_frame(&sample.buffer, flags, context, ptr::null_mut())
        };
        match status {
            0 => Ok(()),
            _ => {
                // No callback follows.
                let mut state = self.lock();
                state.pending = state.pending.saturating_sub(1);
                state.fail();
                Err(failure(status))
            }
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

    /// Failures of finished samples. Most are only known here, because decoding goes
    /// on after [`decode`](Self::decode) has returned.
    pub fn failures(&self) -> Failures {
        let failures = &mut self.lock().failures;
        let result = *failures;
        failures.count = 0;
        result
    }

    /// Forgets frames and failures of what came before, and returns how many frames
    /// that were.
    pub fn restart(&self) -> usize {
        let _ = self.wait();
        self.lock().failures = Failures::default();
        self.take().len()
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

    fn lock(&self) -> MutexGuard<'_, State> {
        let state = self.output.state.lock();
        state.unwrap_or_else(PoisonError::into_inner)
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
    pts_ns: *mut c_void,
    status: i32,
    _: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _: CMTime,
    _: CMTime,
) {
    // SAFETY: `Decoder` keeps the output alive until callbacks have ended.
    let output = unsafe { &*output.cast::<Output>() };
    let mut state = output.state.lock().unwrap_or_else(PoisonError::into_inner);
    state.pending = state.pending.saturating_sub(1);
    if status != 0 {
        state.error.get_or_insert(status);
        state.fail();
    } else {
        state.failures.in_a_row = 0;
        if let Some(image) = NonNull::new(image) {
            // SAFETY: the image is valid during the call and retained beyond it.
            let buffer = unsafe { CFRetained::retain(image) };
            let pts_ns = pts_ns.addr() as i64;
            state.frames.push(Frame { pts_ns, buffer });
        }
    }
    // Under the lock, so that the decoder is still there.
    output.finished.notify_one();
}
