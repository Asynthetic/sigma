//! Scales frames and converts their colors with VideoToolbox.

use std::ptr::{self, NonNull};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::*;
use objc2_video_toolbox::*;

use crate::{Color, Matrix, MediaError, Primaries, Transfer};

pub struct Converter {
    session: CFRetained<VTPixelTransferSession>,
    /// Primaries, transfer and matrix, as far as the file names them.
    colors: [Option<&'static CFString>; 3],
}

impl Converter {
    /// Converts frames with the colors of `source` to sRGB. Where the file says
    /// nothing, VideoToolbox takes a small picture for BT.601 and a larger one for
    /// BT.709, as players do.
    pub fn new(source: Color) -> Result<Self, MediaError> {
        let mut session = ptr::null_mut();
        // SAFETY: the output pointer is writable, and a successful call hands over
        // one reference. The keys and values are strings that belong together.
        unsafe {
            let status = VTPixelTransferSession::create(None, NonNull::from(&mut session));
            let session = NonNull::new(session)
                .filter(|_| status == 0)
                .map(|session| CFRetained::from_raw(session))
                .ok_or(MediaError::Unsupported)?;
            for (key, value) in [
                (
                    kVTPixelTransferPropertyKey_ScalingMode,
                    kVTScalingMode_Normal,
                ),
                (
                    kVTPixelTransferPropertyKey_DownsamplingMode,
                    kVTDownsamplingMode_Average,
                ),
                (
                    kVTPixelTransferPropertyKey_DestinationColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                ),
                (
                    kVTPixelTransferPropertyKey_DestinationTransferFunction,
                    kCVImageBufferTransferFunction_sRGB,
                ),
                // Read for YCbCr only. GPUI's shader knows no other matrix.
                (
                    kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                ),
            ] {
                VTSessionSetProperty(session.as_ref(), key, Some(value));
            }
            Ok(Self {
                session,
                colors: names(source),
            })
        }
    }

    /// Fills `target` with the whole of `frame`.
    pub fn run(&self, frame: &CVPixelBuffer, target: &CVPixelBuffer) -> Result<(), MediaError> {
        // SAFETY: the keys and values are strings that belong together. Nobody
        // else uses the frame yet.
        unsafe {
            let keys = [
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferYCbCrMatrixKey,
            ];
            // The decoder labels every frame, but guesses when only the container
            // knows the colors, and for AV1 even when the stream does.
            for (key, value) in keys.into_iter().zip(self.colors) {
                if let Some(value) = value {
                    frame.set_attachment(key, value, CVAttachmentMode::ShouldPropagate);
                }
            }
            match self.session.transfer_image(frame, target) {
                0 => Ok(()),
                _ => Err(MediaError::Corrupt),
            }
        }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used afterwards.
        unsafe { self.session.invalidate() }
    }
}

fn names(color: Color) -> [Option<&'static CFString>; 3] {
    // SAFETY: these are immutable strings exported by CoreVideo.
    unsafe {
        [
            match color.primaries {
                Primaries::Bt601 => Some(kCVImageBufferColorPrimaries_SMPTE_C),
                Primaries::Bt709 => Some(kCVImageBufferColorPrimaries_ITU_R_709_2),
                Primaries::DisplayP3 => Some(kCVImageBufferColorPrimaries_P3_D65),
                Primaries::Bt2020 => Some(kCVImageBufferColorPrimaries_ITU_R_2020),
                Primaries::Unspecified | Primaries::Other => None,
            },
            match color.transfer {
                Transfer::Bt709 => Some(kCVImageBufferTransferFunction_ITU_R_709_2),
                Transfer::Srgb => Some(kCVImageBufferTransferFunction_sRGB),
                Transfer::Pq => Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ),
                Transfer::Hlg => Some(kCVImageBufferTransferFunction_ITU_R_2100_HLG),
                Transfer::Unspecified | Transfer::Other => None,
            },
            match color.matrix {
                Matrix::Bt601 => Some(kCVImageBufferYCbCrMatrix_ITU_R_601_4),
                Matrix::Bt709 => Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2),
                Matrix::Bt2020 => Some(kCVImageBufferYCbCrMatrix_ITU_R_2020),
                Matrix::Unspecified | Matrix::Other => None,
            },
        ]
    }
}

/// Turns frames upright, which GPUI cannot do while it draws them.
pub struct Turner(CFRetained<VTPixelRotationSession>);

impl Turner {
    /// `rotation` is clockwise and one of 90, 180 and 270.
    pub fn new(rotation: u16) -> Result<Self, MediaError> {
        let mut session = ptr::null_mut();
        // SAFETY: the output pointer is writable, a successful call hands over one
        // reference, and the key and values belong together.
        unsafe {
            let status = VTPixelRotationSession::create(None, NonNull::from(&mut session));
            let session = NonNull::new(session)
                .filter(|_| status == 0)
                .map(|session| CFRetained::from_raw(session))
                .ok_or(MediaError::Unsupported)?;
            let turn = match rotation {
                90 => kVTRotation_CW90,
                180 => kVTRotation_180,
                _ => kVTRotation_CCW90,
            };
            let key = kVTPixelRotationPropertyKey_Rotation;
            VTSessionSetProperty(session.as_ref(), key, Some(turn));
            Ok(Self(session))
        }
    }

    pub fn run(&self, frame: &CVPixelBuffer, target: &CVPixelBuffer) -> Result<(), MediaError> {
        // SAFETY: both buffers are valid, and nobody else uses the target yet.
        match unsafe { self.0.rotate_image(frame, target) } {
            0 => Ok(()),
            _ => Err(MediaError::Corrupt),
        }
    }
}

impl Drop for Turner {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used afterwards.
        unsafe { self.0.invalidate() }
    }
}

/// A new buffer in shared memory.
pub fn buffer(
    width: u32,
    height: u32,
    format: u32,
) -> Result<CFRetained<CVPixelBuffer>, MediaError> {
    // The pool goes, and the buffer stays.
    Pool::new(width, height, format)?
        .take(1)?
        .ok_or(MediaError::TooLarge)
}

/// Reuses buffers in shared memory. One returns to the pool when its last
/// reference is gone, which includes those of the GPU.
pub struct Pool(CFRetained<CVPixelBufferPool>);

impl Pool {
    pub fn new(width: u32, height: u32, format: u32) -> Result<Self, MediaError> {
        let surface = CFDictionary::<CFString, CFType>::empty();
        let number = |value: u32| CFNumber::new_i64(value.into());
        let (width, height, format) = (number(width), number(height), number(format));
        let mut pool = ptr::null_mut();
        // SAFETY: the attributes have the documented types, the output pointer is
        // writable, and a successful call hands over one reference.
        unsafe {
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVPixelBufferWidthKey,
                    kCVPixelBufferHeightKey,
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ],
                &[
                    width.as_ref(),
                    height.as_ref(),
                    format.as_ref(),
                    surface.as_ref(),
                    CFBoolean::new(true),
                ],
            );
            let status = CVPixelBufferPool::create(
                None,
                None,
                Some(attributes.as_opaque()),
                NonNull::from(&mut pool),
            );
            NonNull::new(pool)
                .filter(|_| status == 0)
                .map(|pool| Self(CFRetained::from_raw(pool)))
                .ok_or(MediaError::TooLarge)
        }
    }

    /// `None` while `limit` buffers are in use.
    pub fn take(&self, limit: usize) -> Result<Option<CFRetained<CVPixelBuffer>>, MediaError> {
        let limit = CFNumber::new_i64(limit as i64);
        let mut buffer = ptr::null_mut();
        // SAFETY: as in `new`.
        unsafe {
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPoolAllocationThresholdKey],
                &[limit.as_ref()],
            );
            let status = CVPixelBufferPool::create_pixel_buffer_with_aux_attributes(
                None,
                &self.0,
                Some(attributes.as_opaque()),
                NonNull::from(&mut buffer),
            );
            if status == kCVReturnWouldExceedAllocationThreshold {
                return Ok(None);
            }
            NonNull::new(buffer)
                .filter(|_| status == 0)
                .map(|buffer| Some(CFRetained::from_raw(buffer)))
                .ok_or(MediaError::TooLarge)
        }
    }
}
